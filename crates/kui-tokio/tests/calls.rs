//! Calls by key (MT-5), each in a headless window (`Harness`) whose state
//! owns the rows, the calls, the ack inbox, a stream inbox and the scope that
//! serves them, on a real multi-thread runtime.
//!
//! - The exit: an entry, a cancel and a re-arm on three contracts in
//!   flight, none waiting on another; per-key order over 30 rounds of three
//!   keys with cancels; a stream event that arrives before its job's 201
//!   is held, then adopted once the row learns the job's id.
//! - A duplicate key is refused `Busy`, a full table `Full` (nothing
//!   changed); a start takes the settled row started longest ago; `forget`
//!   and `learn`'s refusals.
//! - A panicking handler fails every pending row `Lost`, and the next
//!   start is refused `Closed` changing nothing (no row made, and a `Lost`
//!   row keeps its `Lost`), and an answer in hand at the panic still lands;
//!   a stale ack settles nothing, and the server's last ack folds into a
//!   full inbox; an answer a full inbox refused is pushed once it drains; a
//!   timeout fails its own row `TimedOut` and no other. Each full inbox is
//!   filled first with answered start and cancel pairs (the inbox holds
//!   `3 * rows` acks). F-623: a timed-out call whose drop panics still
//!   answers its row `TimedOut`.
//! - The end: with the calls dropped, or the scope's soft cancel, the call
//!   in flight still answers; after the soft cancel a start is refused
//!   `Closed`.
//! - B1: with the runtime's one worker held, every refusal (`Backlog`) comes
//!   back in its own frame, and removing the state returns at once.
//! - F-497: a start inside a frame holds its parked server's wake, unless
//!   the calls are made with `direct_wake`.
//! - F-603: a create cancelled after its call answered still names its
//!   job (its late answer read, its id learnt, its stream event matched),
//!   also when that answer waited in the server for a full inbox (two such
//!   on one row, both kept) or the server's last ack folded into it; a
//!   settled ack hands out no late answer; a row whose outcome is unknown
//!   or that learnt an id is never taken by another key, and after the
//!   server's death a full table refuses `Closed`; starts and cancels
//!   racing the close on real threads; a start untaken at the hard cancel,
//!   or behind a handler that panics in its synchronous call, is answered
//!   `Closed` and never runs, and that handler's row fails `Lost`; a
//!   drained `Closed` behind a full inbox cut by the hard cancel ends
//!   `Lost`; a start refused `Backlog` never runs.
//! - F-609: a cancelled create keeps its row until its late answer is
//!   applied, so its id lands on the row that sent it, and a cancelled
//!   running call's stale `Lost` keeps it until `forget`; a final late
//!   answer frees the row; calls made `release_cancelled` free the row at
//!   the cancel; `Rows::keep` holds an app's row from another key until
//!   `forget`; a key's re-arm keeps its row's wait for a cancelled answer;
//!   a stale apply marks the rows only when it ends a wait.
//! - F-603's independent review: a timed-out create retried into the hard
//!   cancel, the soft cancel or an `App` error stays unsure and kept (F);
//!   the race accounts for every request sent (G); an answer the last ack
//!   folds into is settled, not late (J).

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, mpsc};
use std::time::{Duration, Instant};

use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::inbox::{Inbox, InboxTx, Never};
use kui_core::phase::{Config, StateId, Untracked};
use kui_tokio::calls::{Ack, Applied, Calls, Row, Rows};
use kui_tokio::{Failure, Refused, Remote, ReqId, Scope, Serve};
use kui_types::FramePath;
use timing::{MUST_COME, Running, Ticker, recv, settle, strict};

mod timing;

/// What a frame or a state's removal may take, in counted time, on any run:
/// far above the strict run's wall bounds, far below a wait on the wedged
/// runtime, which never ends.
const LOOSE: Duration = Duration::from_secs(2);

/// The scope's grace where a test holds a call in flight through a soft
/// cancel: longer than any stop of the test run (a timing check's fence
/// stops lane runs for minutes), so the hard cancel never comes inside the
/// window the test holds. A call that never answers still fails on the
/// counted minute of the wait that follows.
const GRACE: Duration = Duration::from_mins(10);

/// A press's key (its idempotency key), or a job's id from the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Press(u32),
    Job(u32),
}

use Key::{Job, Press};

type Found = Remote<String, String>;

kui_core::state! {
    /// A job board: the rows a view reads, the calls, the scope that
    /// serves them, and the app's own join of stream events to rows.
    struct Board {
        rows: Local<Rows<Key, String, String>>,
        /// `None` once a test drops the calls.
        calls: Untracked<Option<Calls<Key, String, String, String>>>,
        tasks: Untracked<Scope>,
        /// Every apply's result, in order.
        applied: Untracked<Vec<Applied<Key>>>,
        /// Stream events no row claims yet: (job id, event).
        held: Untracked<Vec<(u32, String)>>,
        /// Stream events joined to their row: (press key, event).
        updates: Untracked<Vec<(Key, String)>>,
        /// The board's own record of its starts: (request, key, body).
        sent: Untracked<Vec<(ReqId, Key, String)>>,
        /// Each row a settling ack left, in order.
        outcomes: Untracked<Vec<Found>>,
        /// The late answers taken, in order.
        late: Untracked<Vec<(ReqId, Result<String, Failure<String>>)>>,
    }
}

/// The job id an answer names (`job-<id>`).
fn job_id(value: &str) -> Option<u32> {
    value.strip_prefix("job-")?.parse().ok()
}

/// The ack inbox's apply: settle, then learn the job id an answer names
/// (`job-<id>`), a settled row's or a late one's (a create cancelled after
/// its call answered, found by the board's record of its request), and adopt
/// the events held for it. It asks every ack for a late answer, so one
/// handed out with a settle would show in `late`.
fn on_ack(s: &mut Board, marks: &mut kui_core::phase::Marks, ack: &mut Ack<String, String>) {
    let applied = ack.apply(&mut s.rows, marks);
    s.applied.get_mut().push(applied);
    let late = ack.late().map(|(req, late)| (req, late.clone()));
    assert_eq!(ack.take_late(), late, "take_late takes what late reads");
    assert_eq!(ack.take_late(), None, "once");
    if let Some(late) = &late {
        s.late.get_mut().push(late.clone());
    }
    let named = match applied {
        Applied::Settled(key) | Applied::Gone(Some(key)) => {
            let found = s
                .rows
                .edit_if(marks, |rows| (rows.get(key).cloned(), false));
            let id = found
                .as_ref()
                .and_then(Remote::value)
                .and_then(|v| job_id(v));
            s.outcomes.get_mut().extend(found);
            id.map(|id| (key, id))
        }
        Applied::Stale { .. } | Applied::Gone(None) => late.and_then(|(req, late)| {
            let id = late.as_ref().ok().and_then(|v| job_id(v))?;
            let key = s.sent.get_mut().iter().find(|(r, ..)| *r == req)?.1;
            Some((key, id))
        }),
    };
    let Some((key, id)) = named else {
        return;
    };
    let learnt = s.rows.edit_if(marks, |rows| {
        let learnt = rows.learn(key, Job(id));
        (learnt, learnt)
    });
    if learnt {
        let held = s.held.get_mut();
        let updates = s.updates.get_mut();
        held.retain(|(job, event)| {
            let adopt = *job == id;
            if adopt {
                updates.push((key, event.clone()));
            }
            !adopt
        });
    }
}

/// The stream inbox's apply: join an event to the row that has its job
/// id, or hold it until one does.
fn on_event(s: &mut Board, marks: &mut kui_core::phase::Marks, event: &mut (u32, String)) {
    let (id, text) = std::mem::take(event);
    let row = s
        .rows
        .edit_if(marks, |rows| (rows.row(Job(id)).map(Row::key), false));
    match row {
        Some(key) => s.updates.get_mut().push((key, text)),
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

/// A window with one `Board`, and the producer end of its stream inbox.
struct Rig {
    harness: Harness,
    st: StateId<Board>,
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
        let tasks = Scope::new(runtime.handle()).with_grace(grace);
        Self::build(rows, opts, direct, tasks, handler)
    }

    /// A window whose board's `tasks` serves the table.
    fn build<F, Fut>(rows: usize, opts: Serve, direct: bool, tasks: Scope, handler: F) -> Self
    where
        F: FnMut(Key, String) -> Fut + Send + 'static,
        Fut: Future<Output = Result<String, String>> + Send + 'static,
    {
        let mut tasks = tasks;
        let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
        let (st, events) = harness.edit(|lease| {
            let (calls, table, acks, server) = kui_tokio::calls::table(lease.changes(), rows);
            let calls = if direct { calls.direct_wake() } else { calls };
            let (stream, events) = Inbox::new(lease.changes(), 16, Never);
            tasks
                .spawn(move |cancel| server.serve(cancel, opts, handler))
                .expect("an open scope");
            let st = lease.insert_state(|cx| Board {
                rows: cx.local(table),
                calls: Untracked::new(Some(calls)),
                tasks: Untracked::new(tasks),
                applied: Untracked::new(Vec::new()),
                held: Untracked::new(Vec::new()),
                updates: Untracked::new(Vec::new()),
                sent: Untracked::new(Vec::new()),
                outcomes: Untracked::new(Vec::new()),
                late: Untracked::new(Vec::new()),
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
                    let started = s.calls.get_mut().as_mut().expect("the calls").try_start(
                        &mut s.rows,
                        marks,
                        key,
                        body.to_owned(),
                    );
                    if let Ok(req) = started {
                        s.sent.get_mut().push((req, key, body.to_owned()));
                    }
                    started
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

    /// Runs `f` on the board in an edit.
    fn update<R>(&mut self, f: impl FnOnce(&mut Board) -> R) -> R {
        let st = self.st;
        self.harness
            .edit(|lease| lease.update(st, |s: &mut Board, _| f(s)))
            .expect("the state")
    }

    /// Reads the board outside the phases.
    fn read<R>(&mut self, f: impl FnOnce(&Board, &kui_core::phase::Lease<'_>) -> R) -> R {
        let lease = self.harness.core_mut().lease();
        f(lease.state(self.st).expect("the state"), &lease)
    }

    fn found(&mut self, key: Key) -> Option<Found> {
        self.read(|s, lease| s.rows.get(lease).get(key).cloned())
    }

    /// Every row in use, whole: its keys, its start's stamp and its state.
    fn table(&mut self) -> Vec<(Key, Option<Key>, ReqId, Found)> {
        self.read(|s, lease| {
            s.rows
                .get(lease)
                .iter()
                .map(|row| (row.key(), row.second(), row.started(), row.remote().clone()))
                .collect()
        })
    }

    /// Runs `f` on the rows in an edit, marked.
    fn edit_rows<R>(&mut self, f: impl FnOnce(&mut Rows<Key, String, String>) -> R) -> R {
        let st = self.st;
        self.harness
            .edit(|lease| lease.update(st, |s: &mut Board, marks| s.rows.edit(marks, f)))
            .expect("the state")
    }

    /// Steps the window until the board has applied a stale ack of `req`.
    fn stale(&mut self, req: u64) {
        let mut running = Running::new();
        let want = Applied::Stale {
            req: ReqId::new(req),
        };
        while !self.applied().contains(&want) {
            assert!(
                running.poll() < MUST_COME,
                "no stale {req}: {:?}",
                self.applied()
            );
            self.harness.step();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Whether `key`'s row is kept from another key's start.
    fn kept(&mut self, key: Key) -> Option<bool> {
        self.read(|s, lease| s.rows.get(lease).row(key).map(Row::is_kept))
    }

    /// Whether `key`'s row is unsure.
    fn unsure(&mut self, key: Key) -> Option<bool> {
        self.read(|s, lease| s.rows.get(lease).row(key).map(Row::is_unsure))
    }

    /// The rows' revision.
    fn revision(&mut self) -> u32 {
        self.read(|s, lease| s.rows.revision(lease))
    }

    /// Waits until the board's scope has no task left: the server has
    /// dropped, its acks pushed but not applied.
    fn ended(&mut self) {
        let mut running = Running::new();
        while self.read(|s, lease| s.tasks.get(lease).live()) > 0 {
            assert!(running.poll() < MUST_COME, "the server's task lived on");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The late answers the board took.
    fn late(&mut self) -> Vec<(ReqId, Result<String, Failure<String>>)> {
        self.read(|s, lease| s.late.get(lease).clone())
    }

    /// Steps the window until `key`'s row settles with `error`.
    fn failed(&mut self, key: Key) -> Failure<String> {
        let row = self.settled(key);
        row.error()
            .cloned()
            .unwrap_or_else(|| panic!("{key:?} did not fail: {row:?}"))
    }

    /// Steps the window until `key`'s row is not pending.
    fn settled(&mut self, key: Key) -> Found {
        let mut running = Running::new();
        loop {
            self.harness.step();
            let now = self.found(key).expect("a row");
            if !now.is_pending() {
                return now;
            }
            assert!(running.poll() < MUST_COME, "{key:?} still pending: {now:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn applied(&mut self) -> Vec<Applied<Key>> {
        self.read(|s, lease| s.applied.get(lease).clone())
    }

    /// Steps the window until the server's last ack is applied.
    fn gone(&mut self) {
        let mut running = Running::new();
        while !self
            .applied()
            .iter()
            .any(|applied| matches!(applied, Applied::Gone(_)))
        {
            assert!(
                running.poll() < MUST_COME,
                "no last ack: {:?}",
                self.applied()
            );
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
    let mut running = Running::new();
    while log.lock().expect("the log").len() < n {
        assert!(running.poll() < MUST_COME, "fewer than {n} logged");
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
    let mut running = Running::new();
    while started.lock().expect("the log").len() < 3 {
        assert!(running.poll() < MUST_COME, "B's call never started");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(rig.cancel(Press(2)), Ok(Some(ReqId::new(2))));
    assert_eq!(
        rig.found(Press(2)),
        Some(Remote::Idle),
        "B cancelled, nothing shown"
    );
    assert_eq!(recv(&gone).as_deref(), Ok("entry B"), "B's call dropped");
    assert_eq!(rig.start(Press(3), "re-arm C"), Ok(ReqId::new(4)));
    assert_eq!(
        rig.found(Press(3)),
        Some(Remote::Pending {
            req: ReqId::new(4),
            last: Some("arm C!".into()),
            error: None,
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
    // Its one answer came stale, `Lost` (dropped while it ran, F-609), so
    // the row is kept for that unknown outcome.
    gates.open(Press(2), 1);
    rig.harness.steps(5);
    assert_eq!(rig.found(Press(2)), Some(Remote::Idle));
    assert_eq!(
        rig.applied(),
        [
            Applied::Settled(Press(3)),
            Applied::Stale { req: ReqId::new(2) },
            Applied::Settled(Press(3)),
            Applied::Settled(Press(1))
        ]
    );
    assert_eq!(rig.late(), [(ReqId::new(2), Err(Failure::Lost))]);
    assert_eq!(
        rig.kept(Press(2)),
        Some(true),
        "B kept: it may have gone out"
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
                let mut running = Running::new();
                while !started
                    .lock()
                    .expect("the log")
                    .iter()
                    .any(|(_, b)| *b == body)
                {
                    assert!(running.poll() < MUST_COME, "{body} never started");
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

/// The two-key join: an update on the stream for `job-7` arrives before
/// the press's 201 names that id. The app holds it; when the answer lands,
/// the row learns `Job(7)` and the held update is adopted, and the next
// update finds the row by its job id at once.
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
    assert_eq!(rig.start(Press(1), "job-7"), Ok(ReqId::new(1)));
    rig.event(7, "update 1 @ 2.15");
    assert_eq!(
        rig.read(|s, lease| s.held.get(lease).clone()),
        [(7, "update 1 @ 2.15".to_owned())],
        "no row claims job 7 before its 201"
    );
    open.add_permits(1);
    assert_eq!(rig.settled(Press(1)), ready(1, "job-7"));
    let (held, updates, key) = rig.read(|s, lease| {
        let rows = s.rows.get(lease);
        (
            s.held.get(lease).clone(),
            s.updates.get(lease).clone(),
            rows.row(Job(7)).map(Row::key),
        )
    });
    assert!(held.is_empty(), "held: {held:?}");
    assert_eq!(
        updates,
        [(Press(1), "update 1 @ 2.15".to_owned())],
        "adopted"
    );
    assert_eq!(key, Some(Press(1)), "the row is found by its job id");
    rig.event(7, "update 2 @ 2.16");
    assert_eq!(
        rig.read(|s, lease| s.updates.get(lease).clone()),
        [
            (Press(1), "update 1 @ 2.15".to_owned()),
            (Press(1), "update 2 @ 2.16".to_owned())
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
                lease.update(st, |s: &mut Board, marks| {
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
    let mut running = Running::new();
    while started.lock().expect("the log").len() < 4 {
        assert!(running.poll() < MUST_COME, "d never started");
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
    let (dropped, gone) = mpsc::channel();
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
                lease.update(st, |s: &mut Board, marks| {
                    s.rows.edit_if(marks, |rows| {
                        let learnt = rows.learn(key, second);
                        (learnt, learnt)
                    })
                })
            })
            .expect("the state")
    };
    assert!(learn(&mut rig, Press(1), Job(7)));
    assert!(learn(&mut rig, Press(1), Job(7)), "the same again");
    assert!(!learn(&mut rig, Press(1), Job(8)), "a second second key");
    assert!(
        !learn(&mut rig, Press(2), Job(7)),
        "another row's second key"
    );
    assert!(!learn(&mut rig, Press(2), Press(1)), "another row's key");
    assert!(!learn(&mut rig, Press(9), Job(9)), "no row");
    assert_eq!(
        rig.start(Job(7), "dup"),
        Err(Refused::Busy),
        "found by its second key"
    );
    assert_eq!(
        rig.cancel(Job(7)),
        Ok(Some(ReqId::new(1))),
        "cancelled by its second key"
    );
    assert_eq!(rig.found(Press(1)), Some(Remote::Idle));
    assert_eq!(rig.cancel(Job(7)), Ok(None), "nothing pending");
    // The server takes the cancel and drops `a`'s call before the gate
    // opens: a call woken before its cancel is taken answers on its own
    // (the round polls the calls in flight first), and would take the
    // permit meant for `again`.
    assert_eq!(recv(&gone).as_deref(), Ok("a"), "a's call dropped");
    // A start by the second key runs the handler with the row's first key.
    gates.open(Press(1), 1);
    assert_eq!(rig.start(Job(7), "again"), Ok(ReqId::new(3)));
    assert_eq!(rig.settled(Press(1)), ready(3, "again!"));
    assert_eq!(
        started.lock().expect("the log").last(),
        Some(&(Press(1), "again".to_owned()))
    );
    // The cancelled call's one answer, `Lost`, came stale first (F-609).
    assert_eq!(
        rig.applied(),
        [
            Applied::Stale { req: ReqId::new(1) },
            Applied::Settled(Press(1))
        ]
    );
}

/// A panicking handler ends the server: every pending row fails `Lost`
/// (the held one too), and the next start is refused `Closed`, changing
/// nothing (F-603): no row is made, and a `Lost` row re-armed by
/// its own key keeps its `Lost`, so it never reads "never sent" for a
/// request that reached its handler.
#[test]
fn a_panicking_handler_fails_every_pending_row_lost_and_the_next_start_is_refused_closed() {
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
    let before = rig.table();
    assert_eq!(rig.start(Press(3), "after"), Err(Refused::Closed));
    assert_eq!(rig.found(Press(3)), None, "no row made");
    assert_eq!(rig.start(Press(1), "again"), Err(Refused::Closed));
    assert_eq!(
        rig.found(Press(1)).and_then(|a| a.error().cloned()),
        Some(Failure::Lost),
        "1's row keeps its Lost"
    );
    assert_eq!(rig.start(Press(2), "again"), Err(Refused::Closed));
    assert_eq!(rig.table(), before, "the refusals changed nothing");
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
    assert_eq!(recv(&gone).as_deref(), Ok("slow"), "its call dropped");
    gates.open(Press(1), 1);
    assert_eq!(rig.start(Press(1), "again"), Ok(ReqId::new(3)));
    assert_eq!(rig.settled(Press(1)), ready(3, "again!"));
}

/// A guard whose drop panics (unless a panic already unwinds): the call
/// that holds it panics as it drops.
struct PanicsInDrop;

impl Drop for PanicsInDrop {
    fn drop(&mut self) {
        assert!(
            std::thread::panicking(),
            "a timed-out call's drop panics, as asked"
        );
    }
}

/// F-623: a timeout keeps the call's `TimedOut` before its future drops, so
/// a drop that panics there (ending the server) still answers the row
/// `TimedOut`, its own answer, instead of the last ack's `Lost`.
#[test]
fn a_timed_out_call_whose_drop_panics_still_answers_timed_out() {
    let runtime = workers(1);
    let opts = Serve::default().timeout(Duration::from_millis(20));
    let mut rig = Rig::new(&runtime, 1, opts, false, |_, _: String| async move {
        let _guard = PanicsInDrop;
        std::future::pending::<()>().await;
        Ok(String::new())
    });
    assert_eq!(rig.start(Press(1), "stuck"), Ok(ReqId::new(1)));
    assert_eq!(rig.failed(Press(1)), Failure::TimedOut);
}

/// A stale ack settles nothing, and the server's last ack folds into a full
/// inbox. Two rows, an inbox of six acks: four answered start and cancel
/// pairs on A fill four; A answers at once and its ack waits unapplied; A
/// is cancelled and started again, and that answer fills the inbox; then
/// B's handler panics, so the server's drop pushes its last ack into the
/// full inbox. The frames apply A's first five acks as stale, the sixth as
/// A's answer with the server gone, which fails B `Lost`.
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
    // Waits until the server has taken `n` starts and its turn has ended,
    // so each answer is in the inbox (or, for the panic, the server gone,
    // its last ack pushed).
    let taken = |n: usize| {
        logged(&started, n);
        settle(&runtime);
    };
    for n in 1..=5 {
        assert_eq!(rig.start(Press(1), "first"), Ok(ReqId::new(n)));
        taken(n as usize);
        assert_eq!(
            rig.cancel(Press(1)),
            Ok(Some(ReqId::new(n))),
            "pending until its ack is applied"
        );
    }
    assert_eq!(rig.start(Press(1), "second"), Ok(ReqId::new(6)));
    taken(6);
    assert_eq!(rig.start(Press(2), "panic"), Ok(ReqId::new(7)));
    taken(7);
    rig.harness.steps(2);
    assert_eq!(rig.found(Press(1)), Some(ready(6, "second")));
    assert_eq!(
        rig.found(Press(2)).and_then(|b| b.error().cloned()),
        Some(Failure::Lost)
    );
    let mut want: Vec<Applied<Key>> = (1..=5)
        .map(|n| Applied::Stale { req: ReqId::new(n) })
        .collect();
    want.push(Applied::Gone(Some(Press(1))));
    assert_eq!(
        rig.applied(),
        want,
        "the first five acks stale, the last folded into the sixth"
    );
}

/// An answer a full inbox refused lands once a frame drains it. One row, an
/// inbox of three acks: two answered start and cancel pairs fill two; the
/// first answer fills the inbox; the row is cancelled and started again,
/// and the second answer is refused and kept as the sender's spare. The
/// frame that applies the first three acks (stale) wakes the server, which
/// pushes the second answer, and the row settles with it.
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
    for n in 1..=3 {
        assert_eq!(rig.start(Press(1), "first"), Ok(ReqId::new(n)));
        logged(&started, n as usize);
        settle(&runtime);
        assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(n))));
    }
    assert_eq!(rig.start(Press(1), "second"), Ok(ReqId::new(4)));
    logged(&started, 4);
    settle(&runtime);
    assert_eq!(rig.settled(Press(1)), ready(4, "second"));
    assert_eq!(
        rig.applied(),
        [
            Applied::Stale { req: ReqId::new(1) },
            Applied::Stale { req: ReqId::new(2) },
            Applied::Stale { req: ReqId::new(3) },
            Applied::Settled(Press(1))
        ],
        "the first three acks stale, the refused fourth pushed again"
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
    assert_eq!(rig.start(Press(1), "job"), Ok(ReqId::new(1)));
    logged(&started, 1);
    let calls = rig.update(|s| s.calls.get_mut().take());
    assert!(calls.is_some());
    drop(calls);
    std::thread::sleep(Duration::from_millis(20));
    gates.open(Press(1), 1);
    assert_eq!(rig.settled(Press(1)), ready(1, "job!"));
    rig.gone();
    assert_eq!(rig.found(Press(1)), Some(ready(1, "job!")));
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
        GRACE,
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
    assert_eq!(rig.start(Press(1), "job"), Ok(ReqId::new(1)));
    // After the call's first poll nothing wakes the server but the cancel.
    let mut running = Running::new();
    while polls.load(Ordering::SeqCst) == 0 {
        assert!(running.poll() < MUST_COME, "the call was never polled");
        std::thread::sleep(Duration::from_millis(1));
    }
    let before = polls.load(Ordering::SeqCst);
    rig.update(|s| s.tasks.get_mut().cancel());
    // The cancel's wake: the server closes its queue, then polls the call.
    let mut running = Running::new();
    while polls.load(Ordering::SeqCst) == before {
        assert!(running.poll() < MUST_COME, "the call was not polled again");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(rig.start(Press(2), "late"), Err(Refused::Closed));
    assert_eq!(rig.found(Press(2)), None, "a refused start makes no row");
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
    assert_eq!(rig.settled(Press(1)), ready(1, "job!"));
    rig.gone();
    assert_eq!(rig.found(Press(1)), Some(ready(1, "job!")));
    assert_eq!(
        *started.lock().expect("the log"),
        ["job"],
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
        GRACE,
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
    recv(&held).expect("the worker is held");
    assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(1))));
    assert_eq!(rig.start(Press(2), "b"), Ok(ReqId::new(3)));
    rig.update(|s| s.tasks.get_mut().cancel());
    let _ = release.send(());
    assert_eq!(
        recv(&gone).as_deref(),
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
    /// A board whose server never runs.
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
/// at once. The 50 ms and 100 ms wall bounds hold on the timing check's
/// strict run; every run bounds each in counted time ([`LOOSE`]), which a
/// stop of the machine does not run out.
#[test]
fn a_wedged_runtime_never_stalls_the_ui() {
    let runtime = workers(1);
    let (release, gate) = mpsc::channel::<()>();
    let (worker_held, held) = mpsc::channel();
    runtime.spawn(async move {
        let _ = worker_held.send(());
        let _ = gate.recv();
    });
    recv(&held).expect("the worker is held");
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
            // This board reads no late answer.
            let _ = ack.apply(&mut s.rows, marks);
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
    let ticker = Ticker::start();
    let mut outcomes = Vec::new();
    for frame in 0..200_u32 {
        let began = Instant::now();
        let counted_from = ticker.now();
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
        let counted = ticker.now() - counted_from;
        assert!(counted < LOOSE, "frame {frame} waited {counted:?} counted");
        if strict() {
            assert!(
                began.elapsed() < Duration::from_millis(50),
                "frame {frame} waited {:?}",
                began.elapsed()
            );
        }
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
    let counted_from = ticker.now();
    harness.edit(|lease| assert!(lease.remove_state(st)));
    let counted = ticker.now() - counted_from;
    assert!(
        counted < LOOSE,
        "removing the state waited {counted:?} counted"
    );
    if strict() {
        assert!(
            removed.elapsed() < Duration::from_millis(100),
            "removing the state waited: {:?}",
            removed.elapsed()
        );
    }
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
                let mut running = Running::new();
                while ran() == 0 {
                    assert!(running.poll() < MUST_COME, "the direct start never ran");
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

/// A handler that logs each body it is given and answers it at once.
fn echo(
    log: &Arc<Mutex<Vec<String>>>,
) -> impl FnMut(Key, String) -> std::future::Ready<Result<String, String>> + Send + 'static {
    let log = Arc::clone(log);
    move |_, body: String| {
        log.lock().expect("the log").push(body.clone());
        std::future::ready(Ok(body))
    }
}

/// The tests' counted time on instants the test moves: a gap of ten
/// minutes (a stop of the machine) counts as [`timing::POLL_MOST`], the
/// gaps around it whole (F-996).
#[test]
fn a_stop_counts_as_one_poll_of_running_time() {
    let start = Instant::now();
    let mut running = Running::new();
    let ms = Duration::from_millis;
    let first = running.poll_at(start + ms(5));
    let resumed = start + ms(5) + Duration::from_mins(10);
    assert_eq!(running.poll_at(resumed) - first, timing::POLL_MOST);
    assert_eq!(
        running.poll_at(resumed + ms(5)) - first,
        timing::POLL_MOST + ms(5)
    );
}

/// [`settle`] waits for the turn a worker is in: a task that marks its
/// start, then runs 200 ms before it marks its end, has ended once settle
/// returns, however late this thread saw it start (F-996).
#[test]
fn settle_waits_for_the_turn_a_worker_is_in() {
    let runtime = workers(2);
    let began = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    let (begins, ends) = (Arc::clone(&began), Arc::clone(&ended));
    runtime.spawn(async move {
        begins.store(true, Ordering::Release);
        std::thread::sleep(Duration::from_millis(200));
        ends.store(true, Ordering::Release);
    });
    let mut running = Running::new();
    while !began.load(Ordering::Acquire) {
        assert!(running.poll() < MUST_COME, "the task began");
        std::thread::sleep(Duration::from_millis(1));
    }
    settle(&runtime);
    assert!(
        ended.load(Ordering::Acquire),
        "settle returned while a worker was still in its turn"
    );
}

/// Holds the runtime's one worker until the returned sender sends or drops.
fn hold(runtime: &tokio::runtime::Runtime) -> mpsc::Sender<()> {
    let (release, wait) = mpsc::channel::<()>();
    let (worker_held, held) = mpsc::channel();
    runtime.spawn(async move {
        let _ = worker_held.send(());
        let _ = wait.recv();
    });
    recv(&held).expect("the worker is held");
    release
}

/// F-603: a create cancelled after its call answered still names its
/// job. Its 201 (`job-9`) waits in the ack inbox when the board cancels the
/// press, and an update for job 9 comes on the stream meanwhile. The frame
/// applies the ack as stale with its request; the board takes the late
/// answer, learns job 9 on the press's row by its record of that request,
/// and adopts the held update; the next update finds the row at once.
#[test]
fn a_create_cancelled_after_its_call_answered_still_names_its_job() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 2, Serve::default(), false, echo(&started));
    assert_eq!(rig.start(Press(1), "job-9"), Ok(ReqId::new(1)));
    logged(&started, 1);
    settle(&runtime);
    assert_eq!(
        rig.cancel(Press(1)),
        Ok(Some(ReqId::new(1))),
        "pending until its ack is applied"
    );
    assert_eq!(rig.found(Press(1)), Some(Remote::Idle));
    rig.events
        .try_push((9, "update 1 @ 2.15".to_owned()))
        .expect("room in the stream inbox");
    rig.harness.step();
    let (applied, late, held, updates, key) = rig.read(|s, lease| {
        (
            s.applied.get(lease).clone(),
            s.late.get(lease).clone(),
            s.held.get(lease).clone(),
            s.updates.get(lease).clone(),
            s.rows.get(lease).row(Job(9)).map(Row::key),
        )
    });
    assert_eq!(applied, [Applied::Stale { req: ReqId::new(1) }]);
    assert_eq!(late, [(ReqId::new(1), Ok("job-9".to_owned()))]);
    assert!(held.is_empty(), "held: {held:?}");
    assert_eq!(
        updates,
        [(Press(1), "update 1 @ 2.15".to_owned())],
        "matched"
    );
    assert_eq!(key, Some(Press(1)), "the row is found by its job id");
    assert_eq!(
        rig.found(Press(1)),
        Some(Remote::Idle),
        "and stays cancelled"
    );
    rig.event(9, "update 2 @ 2.16");
    assert_eq!(
        rig.read(|s, lease| s.updates.get(lease).clone()),
        [
            (Press(1), "update 1 @ 2.15".to_owned()),
            (Press(1), "update 2 @ 2.16".to_owned())
        ]
    );
}

/// F-603: the answers still in the server's hand. One row, an inbox of
/// three acks: A1 to A3's answers fill it and A4's is refused (the sender
/// keeps it); A5 then answers into its slot, and the board cancels A5 while
/// that answer waits, then A6 the same, with A5's still unpushed. The
/// server keeps both, in order, so A7 runs at once; the frames apply A1 to
/// A6 as stale, each read late, and A7 settles the row.
#[test]
fn an_answer_waiting_for_a_full_inbox_when_its_cancel_is_taken_is_read_late() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 1, Serve::default(), false, echo(&started));
    for n in 1..=6_u64 {
        let body = format!("job-{n}");
        assert_eq!(rig.start(Press(1), &body), Ok(ReqId::new(n)));
        logged(&started, n as usize);
        settle(&runtime);
        assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(n))));
    }
    assert_eq!(rig.start(Press(1), "job-7"), Ok(ReqId::new(7)));
    assert_eq!(rig.settled(Press(1)), ready(7, "job-7"));
    let mut want: Vec<Applied<Key>> = (1..=6)
        .map(|n| Applied::Stale { req: ReqId::new(n) })
        .collect();
    want.push(Applied::Settled(Press(1)));
    assert_eq!(rig.applied(), want);
    let late: Vec<(u64, String)> = rig
        .late()
        .into_iter()
        .map(|(req, late)| (req.get(), late.expect("an answer")))
        .collect();
    let want: Vec<(u64, String)> = (1..=6).map(|n| (n, format!("job-{n}"))).collect();
    assert_eq!(late, want, "every cancelled create's answer read late");
}

/// F-603: a late answer the server's last ack folded into. The board cancels
/// a create whose 201 waits in the inbox, and the scope's hard cancel ends
/// the server before a frame runs: its last ack folds into that 201. The
/// frame applies it as `Gone(None)`; the board reads the 201 late and
/// learns job 9 on the press's row.
#[test]
fn a_late_answer_the_last_ack_folded_into_is_read_late() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 1, Serve::default(), false, echo(&started));
    assert_eq!(rig.start(Press(1), "job-9"), Ok(ReqId::new(1)));
    logged(&started, 1);
    settle(&runtime);
    assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(1))));
    rig.update(|s| s.tasks.get_mut().cancel());
    let mut running = Running::new();
    while rig.read(|s, lease| s.tasks.get(lease).live()) > 0 {
        assert!(running.poll() < MUST_COME, "the server's task lived on");
        std::thread::sleep(Duration::from_millis(5));
    }
    rig.gone();
    assert_eq!(rig.applied(), [Applied::Gone(None)]);
    assert_eq!(rig.late(), [(ReqId::new(1), Ok("job-9".to_owned()))]);
    assert_eq!(
        rig.table(),
        [(Press(1), Some(Job(9)), ReqId::new(1), Remote::Idle)],
        "job 9 learnt on the cancelled press's row"
    );
}

/// A settled ack never hands out a late answer: a re-arm that replaces a
/// shown value settles with that value left in its ack, and the board, which
/// asks every ack, reads none.
#[test]
fn a_settled_ack_hands_out_no_late_answer() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 1, Serve::default(), false, echo(&started));
    assert_eq!(rig.start(Press(1), "a"), Ok(ReqId::new(1)));
    assert_eq!(rig.settled(Press(1)), ready(1, "a"));
    assert_eq!(rig.start(Press(1), "b"), Ok(ReqId::new(2)));
    assert_eq!(rig.settled(Press(1)), ready(2, "b"));
    assert_eq!(
        rig.applied(),
        [Applied::Settled(Press(1)), Applied::Settled(Press(1))]
    );
    assert_eq!(rig.late(), [], "no late answer");
}

/// After the server has gone, a table full of the rows it failed `Lost`
/// (kept for their unknown outcome) refuses a new key `Closed`, not
/// `Full`: the service has stopped. Nothing changes.
#[test]
fn a_full_table_after_the_server_has_gone_refuses_a_new_key_closed() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&started);
    let mut rig = Rig::new(
        &runtime,
        2,
        Serve::default(),
        false,
        move |_, body: String| {
            log.lock().expect("the log").push(body.clone());
            async move {
                std::future::pending::<()>().await;
                Ok(body)
            }
        },
    );
    assert_eq!(rig.start(Press(1), "a"), Ok(ReqId::new(1)));
    assert_eq!(rig.start(Press(2), "b"), Ok(ReqId::new(2)));
    // Both calls run before the end, so their outcome is unknown.
    rig.harness.step();
    logged(&started, 2);
    rig.update(|s| s.tasks.get_mut().cancel());
    rig.gone();
    assert_eq!(rig.failed(Press(1)), Failure::Lost);
    assert_eq!(rig.failed(Press(2)), Failure::Lost);
    let before = rig.table();
    assert_eq!(rig.start(Press(3), "c"), Err(Refused::Closed));
    assert_eq!(rig.table(), before, "nothing changed");
}

/// F-603: another key's start never takes a row whose outcome is
/// unknown (`TimedOut` here) or that learnt the server's id: the table
/// refuses `Full` and changes nothing. Once the board forgets the timed-out
/// row, the start takes it; a key's own row is still re-armed.
#[test]
fn a_row_whose_outcome_is_unknown_or_that_learnt_an_id_is_never_taken() {
    let runtime = workers(2);
    let opts = Serve::default().timeout(Duration::from_millis(100));
    let mut rig = Rig::new(&runtime, 2, opts, false, |_, body: String| async move {
        if body == "slow" {
            std::future::pending::<()>().await;
        }
        Ok(body)
    });
    assert_eq!(rig.start(Press(1), "slow"), Ok(ReqId::new(1)));
    assert_eq!(rig.start(Press(2), "job-5"), Ok(ReqId::new(2)));
    assert_eq!(rig.settled(Press(2)), ready(2, "job-5"));
    assert_eq!(rig.failed(Press(1)), Failure::TimedOut);
    let before = rig.table();
    assert_eq!(before[1].1, Some(Job(5)), "2's row learnt job 5");
    assert_eq!(
        rig.read(|s, lease| s.rows.get(lease).evicts(Press(3))),
        None
    );
    assert_eq!(rig.start(Press(3), "c"), Err(Refused::Full));
    assert_eq!(rig.table(), before, "nothing changed");
    let st = rig.st;
    let forgot = rig
        .harness
        .edit(|lease| {
            lease.update(st, |s: &mut Board, marks| {
                s.rows.edit_if(marks, |rows| {
                    let forgot = rows.forget(Press(1));
                    (forgot, forgot)
                })
            })
        })
        .expect("the state");
    assert!(forgot, "a settled row is forgotten");
    // `Full` stamped nothing: the next start is request 3.
    assert_eq!(rig.start(Press(3), "c"), Ok(ReqId::new(3)), "takes 1's row");
    assert_eq!(rig.settled(Press(3)), ready(3, "c"));
    assert_eq!(rig.start(Job(5), "again"), Ok(ReqId::new(4)), "its own");
    assert_eq!(rig.settled(Press(2)), ready(4, "again"));
}

/// A handler that logs each body it is given and answers it at once,
/// except `slow`, which runs until it is dropped.
fn echo_or_slow(
    log: &Arc<Mutex<Vec<String>>>,
) -> impl FnMut(Key, String) -> std::pin::Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
+ Send
+ 'static {
    let log = Arc::clone(log);
    move |_, body: String| {
        log.lock().expect("the log").push(body.clone());
        Box::pin(async move {
            if body == "slow" {
                std::future::pending::<()>().await;
            }
            Ok(body)
        })
    }
}

/// F-609: a create cancelled after it went out keeps its row until its
/// answer comes. Its 201 (`job-9`) waits in the ack inbox when the board
/// cancels the press; another key's start takes the free row, never the
/// kept one, and a third key is refused `Full`, changing nothing. The
/// frame applies the 201 stale: the board learns job 9 on the press's
/// row, still there, and the update for job 9 is matched. A call still
/// running at its cancel answers `Lost`, stale: that row stays kept until
/// the board forgets it, and then a start takes it.
#[test]
fn a_cancelled_create_keeps_its_row_for_its_late_answer_and_a_lost_one_until_forgotten() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 2, Serve::default(), false, echo_or_slow(&started));
    assert_eq!(rig.start(Press(1), "job-9"), Ok(ReqId::new(1)));
    logged(&started, 1);
    settle(&runtime);
    assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(1))));
    assert_eq!(rig.found(Press(1)), Some(Remote::Idle));
    assert_eq!(
        rig.kept(Press(1)),
        Some(true),
        "kept until its answer comes"
    );
    assert_eq!(rig.start(Press(2), "slow"), Ok(ReqId::new(2)), "a free row");
    assert_eq!(
        rig.found(Press(1)),
        Some(Remote::Idle),
        "never the kept one"
    );
    let before = rig.table();
    assert_eq!(
        rig.read(|s, lease| s.rows.get(lease).evicts(Press(3))),
        None
    );
    assert_eq!(rig.start(Press(3), "c"), Err(Refused::Full));
    assert_eq!(rig.table(), before, "nothing changed");
    rig.events
        .try_push((9, "update 1 @ 2.15".to_owned()))
        .expect("room in the stream inbox");
    rig.stale(1);
    let (late, held, updates) = rig.read(|s, lease| {
        (
            s.late.get(lease).clone(),
            s.held.get(lease).clone(),
            s.updates.get(lease).clone(),
        )
    });
    assert_eq!(late, [(ReqId::new(1), Ok("job-9".to_owned()))]);
    assert!(held.is_empty(), "held: {held:?}");
    assert_eq!(
        updates,
        [(Press(1), "update 1 @ 2.15".to_owned())],
        "matched"
    );
    assert_eq!(
        rig.read(|s, lease| s.rows.get(lease).row(Job(9)).map(Row::key)),
        Some(Press(1)),
        "job 9 learnt on the press's row"
    );
    // The slow call, cancelled while it runs: its one answer is `Lost`.
    logged(&started, 2);
    assert_eq!(rig.cancel(Press(2)), Ok(Some(ReqId::new(2))));
    rig.stale(2);
    assert_eq!(
        rig.late().last(),
        Some(&(ReqId::new(2), Err(Failure::Lost)))
    );
    assert_eq!(rig.kept(Press(2)), Some(true), "it may have gone out");
    assert_eq!(rig.start(Press(3), "c"), Err(Refused::Full));
    assert!(rig.edit_rows(|rows| rows.forget(Press(2))), "reconciled");
    assert_eq!(rig.start(Press(3), "c"), Ok(ReqId::new(3)), "takes 2's row");
    assert_eq!(rig.settled(Press(3)), ready(3, "c"));
}

/// F-609: a cancelled call whose late answer is final (a value that names
/// no job) frees its row once that answer is applied: until then another
/// key's start is refused `Full`, changing nothing; after it, that start
/// takes the row.
#[test]
fn a_cancelled_rows_final_late_answer_frees_it() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 1, Serve::default(), false, echo(&started));
    assert_eq!(rig.start(Press(1), "quote"), Ok(ReqId::new(1)));
    logged(&started, 1);
    settle(&runtime);
    assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(1))));
    assert_eq!(
        rig.kept(Press(1)),
        Some(true),
        "kept until its answer comes"
    );
    let before = rig.table();
    assert_eq!(rig.start(Press(2), "b"), Err(Refused::Full));
    assert_eq!(rig.table(), before, "nothing changed");
    rig.stale(1);
    assert_eq!(rig.late(), [(ReqId::new(1), Ok("quote".to_owned()))]);
    assert_eq!(rig.kept(Press(1)), Some(false), "its answer came: free");
    assert_eq!(rig.start(Press(2), "b"), Ok(ReqId::new(2)), "takes 1's row");
    assert_eq!(rig.settled(Press(2)), ready(2, "b"));
}

/// A handler that answers each body at once, except `slow`, which runs
/// until it is dropped, and `app`, which fails with the handler's own
/// error.
fn slow_or_app(
    _: Key,
    body: String,
) -> std::pin::Pin<Box<dyn Future<Output = Result<String, String>> + Send>> {
    Box::pin(async move {
        match body.as_str() {
            "slow" => std::future::pending().await,
            "app" => Err("refused".to_owned()),
            _ => Ok(body),
        }
    })
}

/// A create that timed out may have gone out (F-609, the sticky unsure
/// mark). Its key's retry, untaken when the scope's hard cancel ends the
/// server, is answered `Closed`; the row reads `Closed` but stays unsure
/// and kept, so another key's start is refused `Full`, until the board
/// forgets it.
#[test]
fn a_timed_out_row_retried_into_the_hard_cancel_stays_unsure() {
    let runtime = workers(1);
    let opts = Serve::default().timeout(Duration::from_millis(50));
    let mut rig = Rig::new(&runtime, 1, opts, false, slow_or_app);
    assert_eq!(rig.start(Press(1), "slow"), Ok(ReqId::new(1)));
    assert_eq!(rig.failed(Press(1)), Failure::TimedOut);
    assert_eq!(rig.unsure(Press(1)), Some(true));
    let release = hold(&runtime);
    assert_eq!(
        rig.start(Press(1), "retry"),
        Ok(ReqId::new(2)),
        "its own row"
    );
    rig.update(|s| s.tasks.get_mut().cancel());
    drop(release);
    assert_eq!(rig.failed(Press(1)), Failure::Closed, "the retry never ran");
    assert_eq!(
        (rig.unsure(Press(1)), rig.kept(Press(1))),
        (Some(true), Some(true)),
        "the first may have gone out"
    );
    let before = rig.table();
    assert_eq!(rig.start(Press(2), "b"), Err(Refused::Closed));
    assert_eq!(rig.table(), before, "nothing changed");
}

/// Point F with the soft cancel: the retry of a timed-out create is
/// drained `Closed` within the scope's grace; the row stays unsure.
#[test]
fn a_timed_out_row_retried_into_the_soft_cancel_stays_unsure() {
    let runtime = workers(1);
    let opts = Serve::default().timeout(Duration::from_millis(50));
    let grace = Duration::from_millis(500);
    let mut rig = Rig::with_grace(&runtime, 1, opts, false, grace, slow_or_app);
    assert_eq!(rig.start(Press(1), "slow"), Ok(ReqId::new(1)));
    assert_eq!(rig.failed(Press(1)), Failure::TimedOut);
    let release = hold(&runtime);
    assert_eq!(rig.start(Press(1), "retry"), Ok(ReqId::new(2)));
    rig.update(|s| s.tasks.get_mut().cancel());
    drop(release);
    assert_eq!(rig.failed(Press(1)), Failure::Closed, "drained, never run");
    assert_eq!(
        (rig.unsure(Press(1)), rig.kept(Press(1))),
        (Some(true), Some(true))
    );
}

/// Point F with the handler's own error: a timed-out create retried into
/// an `App` failure stays unsure, so on a full table another key's start
/// is refused `Full`, changing nothing; once forgotten, the row is taken.
#[test]
fn a_timed_out_row_retried_into_an_app_error_stays_unsure_and_the_table_full() {
    let runtime = workers(2);
    let opts = Serve::default().timeout(Duration::from_millis(50));
    let mut rig = Rig::new(&runtime, 1, opts, false, slow_or_app);
    assert_eq!(rig.start(Press(1), "slow"), Ok(ReqId::new(1)));
    assert_eq!(rig.failed(Press(1)), Failure::TimedOut);
    assert_eq!(rig.start(Press(1), "app"), Ok(ReqId::new(2)));
    assert_eq!(rig.failed(Press(1)), Failure::App("refused".to_owned()));
    assert_eq!(rig.unsure(Press(1)), Some(true));
    let before = rig.table();
    assert_eq!(rig.start(Press(2), "b"), Err(Refused::Full));
    assert_eq!(rig.table(), before, "nothing changed");
    assert!(rig.edit_rows(|rows| rows.forget(Press(1))), "reconciled");
    assert_eq!(rig.start(Press(2), "b"), Ok(ReqId::new(3)));
    assert_eq!(rig.settled(Press(2)), ready(3, "b"));
}

/// An answer the server's last ack folds into settles its row, so it is
/// not late (F-609). A value settles, the
/// key's re-arm answers while the window applies nothing, and the scope's
/// hard cancel ends the server: the last ack folds into that answer.
#[test]
fn a_settled_answer_the_last_ack_folds_into_is_not_late() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 1, Serve::default(), false, echo(&started));
    assert_eq!(rig.start(Press(1), "a"), Ok(ReqId::new(1)));
    assert_eq!(rig.settled(Press(1)), ready(1, "a"));
    assert_eq!(rig.start(Press(1), "b"), Ok(ReqId::new(2)));
    logged(&started, 2);
    settle(&runtime);
    rig.update(|s| s.tasks.get_mut().cancel());
    rig.ended();
    rig.gone();
    assert_eq!(
        rig.applied(),
        [Applied::Settled(Press(1)), Applied::Gone(Some(Press(1)))]
    );
    assert_eq!(rig.found(Press(1)), Some(ready(2, "b")));
    assert!(rig.late().is_empty(), "late: {:?}", rig.late());
}

/// A key's re-arm of its row while it waits for a cancelled request's
/// answer keeps the wait: that answer, applied after the re-arm, still
/// ends it. A `Lost` (the call cancelled while it ran) makes the row
/// unsure, and the retry's value does not clear that; a value (the call
/// had answered) leaves the row free once the retry settles. The stale
/// apply that ends a wait marks the rows.
#[test]
fn a_re_armed_row_keeps_the_wait_for_its_cancelled_answer() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 2, Serve::default(), false, echo_or_slow(&started));
    assert_eq!(rig.start(Press(1), "slow"), Ok(ReqId::new(1)));
    logged(&started, 1);
    assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(1))));
    assert_eq!(rig.start(Press(1), "b"), Ok(ReqId::new(2)), "re-armed");
    assert_eq!(rig.settled(Press(1)), ready(2, "b"));
    assert!(
        rig.applied()
            .contains(&Applied::Stale { req: ReqId::new(1) }),
        "{:?}",
        rig.applied()
    );
    assert_eq!(rig.late(), [(ReqId::new(1), Err(Failure::Lost))]);
    assert_eq!(
        (rig.unsure(Press(1)), rig.kept(Press(1))),
        (Some(true), Some(true)),
        "its first may have gone out"
    );
    assert_eq!(rig.start(Press(2), "c"), Ok(ReqId::new(3)));
    logged(&started, 3);
    settle(&runtime);
    assert_eq!(rig.cancel(Press(2)), Ok(Some(ReqId::new(3))));
    assert_eq!(rig.start(Press(2), "d"), Ok(ReqId::new(4)), "re-armed");
    assert_eq!(rig.kept(Press(2)), Some(true), "waits for 3's answer");
    // "d" may answer before this step, and its settle marks the rows too:
    // the unit test `a_stale_apply_that_ends_a_wait_reports_the_rows_changed`
    // pins the stale apply's own mark.
    let before = rig.revision();
    rig.stale(3);
    assert_ne!(rig.revision(), before, "the wait's end marked the rows");
    assert_eq!(rig.settled(Press(2)), ready(4, "d"));
    assert_eq!(
        (rig.unsure(Press(2)), rig.kept(Press(2))),
        (Some(false), Some(false)),
        "3 answered: free"
    );
}

/// A stale apply on a row that waits for nothing (calls made
/// `release_cancelled`) changes no row and marks nothing.
#[test]
fn a_stale_apply_on_a_row_that_waits_for_nothing_marks_nothing() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 1, Serve::default(), false, echo(&started));
    rig.update(|s| {
        let calls = s.calls.get_mut().take().expect("the calls");
        *s.calls.get_mut() = Some(calls.release_cancelled());
    });
    assert_eq!(rig.start(Press(1), "a"), Ok(ReqId::new(1)));
    logged(&started, 1);
    settle(&runtime);
    assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(1))));
    let before = rig.revision();
    rig.stale(1);
    assert_eq!(rig.revision(), before, "nothing marked");
}

/// F-609: calls made `release_cancelled` (a search, a quote) free a row at
/// its cancel: another key's start takes it before its late answer comes,
/// and that answer settles nothing.
#[test]
fn calls_made_release_cancelled_free_a_row_at_its_cancel() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 2, Serve::default(), false, echo(&started));
    rig.update(|s| {
        let calls = s.calls.get_mut().take().expect("the calls");
        *s.calls.get_mut() = Some(calls.release_cancelled());
    });
    assert_eq!(rig.start(Press(1), "a"), Ok(ReqId::new(1)));
    logged(&started, 1);
    settle(&runtime);
    assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(1))));
    assert_eq!(rig.kept(Press(1)), Some(false), "free at its cancel");
    assert_eq!(rig.start(Press(2), "b"), Ok(ReqId::new(2)));
    assert_eq!(
        rig.read(|s, lease| s.rows.get(lease).evicts(Press(3))),
        Some(Press(1))
    );
    assert_eq!(rig.start(Press(3), "c"), Ok(ReqId::new(3)), "takes 1's row");
    assert_eq!(rig.settled(Press(3)), ready(3, "c"));
    assert_eq!(rig.found(Press(1)), None, "taken");
    assert!(
        rig.applied()
            .contains(&Applied::Stale { req: ReqId::new(1) }),
        "its answer came stale: {:?}",
        rig.applied()
    );
}

/// F-609: `Rows::keep` holds a row whose handler's own error means "sent,
/// outcome unknown" until the board forgets it: another key's start takes
/// a row with an `App` error the board did not keep, never the kept one,
/// and once forgotten the kept row is free.
#[test]
fn rows_keep_holds_an_app_row_until_forgotten() {
    let runtime = workers(2);
    let mut rig = Rig::new(&runtime, 2, Serve::default(), false, |_, body: String| {
        std::future::ready(if body == "reset" {
            Err("connection reset".to_owned())
        } else {
            Ok(body)
        })
    });
    assert_eq!(rig.start(Press(1), "reset"), Ok(ReqId::new(1)));
    assert_eq!(
        rig.failed(Press(1)),
        Failure::App("connection reset".into())
    );
    assert_eq!(rig.kept(Press(1)), Some(false), "an App error is final");
    assert!(rig.edit_rows(|rows| rows.keep(Press(1))));
    assert!(!rig.edit_rows(|rows| rows.keep(Press(9))), "no such row");
    assert_eq!(rig.kept(Press(1)), Some(true));
    assert_eq!(rig.start(Press(2), "reset"), Ok(ReqId::new(2)));
    assert_eq!(
        rig.failed(Press(2)),
        Failure::App("connection reset".into())
    );
    assert_eq!(
        rig.read(|s, lease| s.rows.get(lease).evicts(Press(3))),
        Some(Press(2)),
        "the row not kept, though 1's is older"
    );
    assert_eq!(rig.start(Press(3), "c"), Ok(ReqId::new(3)));
    assert_eq!(rig.settled(Press(3)), ready(3, "c"));
    assert_eq!(
        rig.read(|s, lease| s.rows.get(lease).evicts(Press(4))),
        Some(Press(3)),
        "still never the kept one"
    );
    assert!(rig.edit_rows(|rows| rows.forget(Press(1))));
    assert_eq!(
        rig.read(|s, lease| s.rows.get(lease).evicts(Press(4))),
        None,
        "1's row is free"
    );
    assert_eq!(rig.start(Press(4), "d"), Ok(ReqId::new(4)));
    assert_eq!(rig.settled(Press(4)), ready(4, "d"));
    assert_eq!(
        rig.found(Press(3)),
        Some(ready(3, "c")),
        "3's row untouched"
    );
}

kui_core::state! {
    /// A plain-data board for the race: its rows and calls only.
    struct Racer {
        rows: Local<Rows<u32, u64, ()>>,
        calls: Untracked<Calls<u32, u64, u64, ()>>,
        /// Each ack's apply, with the row it settled, if any, and its late
        /// answer.
        acks: Untracked<RaceAcks>,
    }
}

/// One snapshot of a row: its start's stamp and its state.
type Snap = Option<(ReqId, Remote<u64, ()>)>;

/// Each ack the race's board applied, with the row it settled, if any, and
/// its late answer ([`Ack::late`]).
type RaceAcks = Vec<(Applied<u32>, Option<Remote<u64, ()>>, Option<Late>)>;

/// A late answer: its request and result.
type Late = (ReqId, Result<u64, Failure<()>>);

/// A window with one `Racer` of four rows, served in `scope` by a handler
/// that logs each body it gets and answers it after one yield.
fn racer(scope: &mut Scope, ran: &Arc<Mutex<Vec<u64>>>) -> (Harness, StateId<Racer>) {
    let log = Arc::clone(ran);
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let st = harness.edit(|lease| {
        let (calls, table, acks, server) = kui_tokio::calls::table(lease.changes(), 4);
        scope
            .spawn(move |cancel| {
                server.serve(cancel, Serve::default(), move |_, body: u64| {
                    log.lock().expect("the log").push(body);
                    async move {
                        tokio::task::yield_now().await;
                        Ok(body)
                    }
                })
            })
            .expect("an open scope");
        let st = lease.insert_state(|cx| Racer {
            rows: cx.local(table),
            calls: Untracked::new(calls),
            acks: Untracked::new(Vec::new()),
        });
        lease.own_inbox(acks, st, |s: &mut Racer, marks, ack| {
            let applied = ack.apply(&mut s.rows, marks);
            let row = match applied {
                Applied::Settled(key) | Applied::Gone(Some(key)) => s
                    .rows
                    .edit_if(marks, |rows| (rows.get(key).cloned(), false)),
                _ => None,
            };
            let late = ack.late().map(|(req, result)| (req, result.clone()));
            s.acks.get_mut().push((applied, row, late));
        });
        st
    });
    (harness, st)
}

fn snap(harness: &mut Harness, st: StateId<Racer>, key: u32) -> Snap {
    let lease = harness.core_mut().lease();
    let rows = lease.state(st).expect("the state").rows.get(&lease);
    rows.row(key)
        .map(|row| (row.started(), row.remote().clone()))
}

/// Steps the window until the server's last ack is applied and no row is
/// pending; returns every ack applied.
fn race_settled(harness: &mut Harness, st: StateId<Racer>, round: u64) -> RaceAcks {
    let mut running = Running::new();
    loop {
        harness.step();
        {
            let lease = harness.core_mut().lease();
            let s = lease.state(st).expect("the state");
            let acks = s.acks.get(&lease);
            let gone = acks
                .iter()
                .any(|(applied, ..)| matches!(applied, Applied::Gone(_)));
            if gone && s.rows.get(&lease).pending() == 0 {
                return acks.clone();
            }
        }
        assert!(
            running.poll() < MUST_COME,
            "round {round}: a row never settled"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// One round of the race (see the test); returns how many starts ran, were
/// refused, and were answered `Closed`.
fn race_round(runtime: &tokio::runtime::Runtime, round: u64) -> [usize; 3] {
    let ran = Arc::new(Mutex::new(Vec::<u64>::new()));
    let mut scope = Scope::new(runtime.handle()).with_grace(GRACE);
    let (mut harness, st) = racer(&mut scope, &ran);
    let go = Arc::new(Barrier::new(2));
    let closer = {
        let go = Arc::clone(&go);
        std::thread::spawn(move || {
            go.wait();
            std::thread::sleep(Duration::from_micros(round % 12 * 400));
            scope.cancel();
            scope
        })
    };
    let (mut sent, mut refused) = (Vec::new(), Vec::new());
    go.wait();
    for pass in 0..150_u64 {
        for key in 0..4_u32 {
            let before = snap(&mut harness, st, key);
            let pending = before.as_ref().is_some_and(|(_, r)| r.is_pending());
            if pending && (pass + u64::from(key)) % 3 != 0 {
                continue;
            }
            let body = round * 10_000 + pass * 10 + u64::from(key);
            let outcome = harness
                .edit(|lease| {
                    lease.update(st, |s: &mut Racer, marks| {
                        let calls = s.calls.get_mut();
                        if pending {
                            calls.cancel(&mut s.rows, marks, key).map(|_| None)
                        } else {
                            calls.try_start(&mut s.rows, marks, key, body).map(Some)
                        }
                    })
                })
                .expect("the state");
            match outcome {
                Ok(Some(req)) => sent.push((req, body)),
                Ok(None) => {}
                Err(Refused::Closed | Refused::Backlog) => {
                    let what = if pending { "cancel" } else { "start" };
                    assert_eq!(
                        snap(&mut harness, st, key),
                        before,
                        "round {round}: a refused {what} changed key {key}'s row"
                    );
                    if !pending {
                        refused.push(body);
                    }
                }
                Err(other) => panic!("round {round}: refused {other:?}"),
            }
        }
        harness.step();
    }
    let _scope = closer.join().expect("the closer");
    let acks = race_settled(&mut harness, st, round);
    let ran = ran.lock().expect("the log").clone();
    for body in &refused {
        assert!(!ran.contains(body), "round {round}: refused {body} ran");
    }
    let mut answered_closed = 0;
    let mut answered = Vec::new();
    for (applied, row, late) in &acks {
        assert!(
            !matches!(
                row,
                Some(Remote::Failed {
                    error: Failure::Lost,
                    ..
                })
            ),
            "round {round}: a row failed Lost within the grace: {applied:?} {row:?}"
        );
        let req = match (applied, row, late) {
            (Applied::Stale { req }, _, Some((answered, _))) => {
                assert_eq!(answered, req, "round {round}: its own late answer");
                *req
            }
            (Applied::Stale { req }, ..) => panic!("round {round}: stale {req:?}, no late answer"),
            (_, Some(Remote::Ready { req, .. } | Remote::Failed { req, .. }), _) => *req,
            (Applied::Gone(None), _, Some((req, _))) => *req,
            _ => continue,
        };
        answered.push(req.get());
        let body = sent
            .iter()
            .find(|(r, _)| *r == req)
            .map(|(_, b)| *b)
            .unwrap_or_else(|| panic!("round {round}: an ack for unsent {req:?}"));
        if let Some(Remote::Failed {
            error: Failure::Closed,
            ..
        }) = row
        {
            assert!(
                !ran.contains(&body),
                "round {round}: {body} ran, answered Closed"
            );
            answered_closed += 1;
        }
    }
    answered.sort_unstable();
    let twice: Vec<_> = answered.windows(2).filter(|w| w[0] == w[1]).collect();
    assert!(twice.is_empty(), "round {round}: answered twice: {twice:?}");
    // F-609: one final answer each, settled or stale.
    let mut sent_reqs: Vec<u64> = sent.iter().map(|(req, _)| req.get()).collect();
    sent_reqs.sort_unstable();
    assert_eq!(
        answered, sent_reqs,
        "round {round}: a sent request unanswered"
    );
    assert!(harness.edit(|lease| lease.remove_state(st)));
    [ran.len(), refused.len(), answered_closed]
}

/// F-603: starts and cancels race the soft cancel's close on real
/// threads. Each of 60 rounds runs a table of four rows on two workers; a
/// third thread cancels the server's scope at a different point of the
/// round, while the UI thread starts every settled key and cancels some
/// pending ones, a frame between passes. In every round:
/// - a start or cancel refused `Closed` (or `Backlog`) left its row exactly
///   as it was, and a refused start never ran;
/// - every row that settled `Closed` was a start the handler never got;
/// - every ack names a request a start returned (a refused stamp never
///   reaches the server), no request is answered twice, and no row is left
///   pending;
/// - every request sent is answered exactly once (F-609): its row settled,
///   or stale with its late answer (a cancelled call's own, or `Lost`);
///   no row settles `Lost`, since the grace lets every call answer.
///
/// The drained-`Closed` path is reached in some rounds only (a count is
/// printed, not asserted). The server's drop is not raced here (the
/// grace lets every call answer first): its paths are pinned by the
/// deterministic tests below and the calls' loom model
/// (`tests/loom_calls.rs`), whose window drains the inbox while the server
/// drops.
#[test]
fn starts_and_cancels_racing_the_close_on_real_threads_change_nothing_when_refused() {
    let runtime = workers(2);
    let mut totals = [0; 3];
    for round in 0..60 {
        for (total, n) in totals.iter_mut().zip(race_round(&runtime, round)) {
            *total += n;
        }
    }
    let [ran, refused, closed] = totals;
    assert!(
        refused > 0 && ran > 0,
        "the close never landed mid-round: {refused} refused, {ran} ran"
    );
    eprintln!("race: {ran} ran, {refused} refused, {closed} answered Closed");
}

/// F-603: the scope's hard cancel (no grace) ends the server with A's
/// call in flight and B's start still in the queue. The server's drop
/// answers B `Closed` (its handler never got it) and fails A `Lost`.
#[test]
fn a_start_untaken_at_the_hard_cancel_fails_closed_and_the_call_in_flight_lost() {
    let runtime = workers(1);
    let gates = Arc::new(Gates::default());
    let started = Arc::new(Mutex::new(Vec::new()));
    let (dropped, gone) = mpsc::channel();
    let mut rig = Rig::new(
        &runtime,
        3,
        Serve::default(),
        false,
        gated(&gates, &started, &dropped),
    );
    assert_eq!(rig.start(Press(1), "a"), Ok(ReqId::new(1)));
    logged(&started, 1);
    let release = hold(&runtime);
    assert_eq!(rig.start(Press(2), "b"), Ok(ReqId::new(2)));
    rig.update(|s| s.tasks.get_mut().cancel());
    drop(release);
    assert_eq!(
        rig.settled(Press(2)),
        Remote::Failed {
            req: ReqId::new(2),
            error: Failure::Closed,
            last: None
        },
        "b never ran"
    );
    assert_eq!(rig.failed(Press(1)), Failure::Lost);
    assert_eq!(recv(&gone).as_deref(), Ok("a"), "a's call dropped");
    let bodies: Vec<String> = started
        .lock()
        .expect("the log")
        .iter()
        .map(|(_, body)| body.clone())
        .collect();
    assert_eq!(bodies, ["a"], "b never ran");
}

/// F-603: a handler that panics in its synchronous call, before its
/// future exists, fails its own row `Lost` (its call may have begun); the
/// start queued behind it, which the server never took, is answered
/// `Closed` by the server's drop and never runs. Both starts are sent while
/// the runtime's one worker is held, so one take finds them both.
#[test]
fn a_handler_panicking_in_its_synchronous_call_fails_lost_and_the_start_behind_it_closed() {
    let runtime = workers(1);
    let started = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&started);
    let mut rig = Rig::new(
        &runtime,
        3,
        Serve::default(),
        false,
        move |_, body: String| {
            log.lock().expect("the log").push(body.clone());
            assert!(body != "panic", "the handler panics, as asked");
            std::future::ready(Ok(body))
        },
    );
    let release = hold(&runtime);
    assert_eq!(rig.start(Press(1), "panic"), Ok(ReqId::new(1)));
    assert_eq!(rig.start(Press(2), "behind"), Ok(ReqId::new(2)));
    drop(release);
    assert_eq!(rig.failed(Press(1)), Failure::Lost);
    assert_eq!(
        rig.settled(Press(2)),
        Remote::Failed {
            req: ReqId::new(2),
            error: Failure::Closed,
            last: None
        }
    );
    assert_eq!(
        *started.lock().expect("the log"),
        ["panic"],
        "behind never ran"
    );
}

/// F-603: the soft cancel's drain answers a queued start `Closed`, but
/// the ack inbox is full (two rows, six answers: A's five stale answers
/// and A's sixth), so that answer waits in the server; the hard cancel at
/// the grace ends the server with it in hand. The server's last ack folds
/// into the full inbox, so B's row ends `Lost`, and nothing hangs.
#[test]
fn a_drained_closed_behind_a_full_inbox_cut_by_the_hard_cancel_ends_lost() {
    let runtime = workers(1);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::with_grace(
        &runtime,
        2,
        Serve::default(),
        false,
        Duration::from_millis(200),
        echo(&started),
    );
    // Each answered (pushed, not applied) before its cancel: stale.
    for n in 1..=5 {
        assert_eq!(rig.start(Press(1), "first"), Ok(ReqId::new(n)));
        logged(&started, n as usize);
        settle(&runtime);
        assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(n))));
    }
    assert_eq!(rig.start(Press(1), "second"), Ok(ReqId::new(6)));
    logged(&started, 6);
    settle(&runtime);
    let release = hold(&runtime);
    assert_eq!(rig.start(Press(2), "never"), Ok(ReqId::new(7)));
    rig.update(|s| s.tasks.get_mut().cancel());
    drop(release);
    // The server's task ends at the hard cancel, the frames untouched.
    let mut running = Running::new();
    while rig.read(|s, lease| s.tasks.get(lease).live()) > 0 {
        assert!(running.poll() < MUST_COME, "the server's task lived on");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        rig.failed(Press(2)),
        Failure::Lost,
        "never Closed, never hung"
    );
    assert_eq!(rig.found(Press(1)), Some(ready(6, "second")));
    assert_eq!(
        rig.applied(),
        [
            Applied::Stale { req: ReqId::new(1) },
            Applied::Stale { req: ReqId::new(2) },
            Applied::Stale { req: ReqId::new(3) },
            Applied::Stale { req: ReqId::new(4) },
            Applied::Stale { req: ReqId::new(5) },
            Applied::Gone(Some(Press(1)))
        ]
    );
    assert_eq!(
        *started.lock().expect("the log"),
        ["first", "first", "first", "first", "first", "second"]
    );
}

/// F-603: a start refused `Backlog` never runs. The runtime's one
/// worker is held while the board fills the queue (a table of three rows,
/// a queue of eight: two starts, then three start-and-cancel pairs) and one
/// more start is refused `Backlog`, its row unchanged. Released, the server
/// runs exactly the starts the queue took, and a later start (the positive
/// control) runs too.
#[test]
fn a_start_refused_backlog_never_runs_once_the_worker_is_released() {
    let runtime = workers(1);
    let started = Arc::new(Mutex::new(Vec::new()));
    let mut rig = Rig::new(&runtime, 3, Serve::default(), false, echo(&started));
    let release = hold(&runtime);
    assert!(rig.start(Press(0), "a").is_ok());
    assert!(rig.start(Press(1), "b").is_ok());
    for n in 0..3 {
        assert!(rig.start(Press(2), &format!("c{n}")).is_ok());
        assert!(matches!(rig.cancel(Press(2)), Ok(Some(_))));
    }
    let before = rig.table();
    assert_eq!(rig.start(Press(2), "refused"), Err(Refused::Backlog));
    assert_eq!(rig.table(), before, "the refusal changed nothing");
    drop(release);
    assert_eq!(rig.settled(Press(0)), ready(1, "a"));
    assert_eq!(rig.settled(Press(1)), ready(2, "b"));
    assert!(rig.start(Press(2), "after").is_ok());
    assert_eq!(
        rig.settled(Press(2)).value().map(String::as_str),
        Some("after")
    );
    rig.harness.steps(3);
    assert_eq!(
        *started.lock().expect("the log"),
        ["a", "b", "c0", "c1", "c2", "after"],
        "the refused start never ran"
    );
}
