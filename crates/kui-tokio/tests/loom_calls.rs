//! loom models of the keyed calls (F-609; MT-5, F-603): the UI's
//! `Calls::try_start` and `Calls::cancel` racing the server's take, its
//! closing drain and its drop, over the outbox's queue, under every
//! interleaving up to the preemption bound, with the window draining the
//! ack inbox while the server runs and drops. What they hold:
//! - a refusal changes nothing: a start or cancel refused for any reason
//!   leaves every row as it was;
//! - every request sent gets exactly one final answer: its own ack
//!   (settling its row, or stale once cancelled), or, for a row still
//!   pending at the server's end, the last ack's `Lost`; no ack names a
//!   request twice, or one never sent; one row's answers come in request
//!   order. The one exception is the server's drop with the inbox still
//!   full after its retry: the answers it holds are lost, and each row
//!   that waited for one turns unsure at the last ack (the small-inbox
//!   model);
//! - `Closed` only for a request no handler saw (a cancelled one included),
//!   and no handler sees a refused start;
//! - after the last ack no row waits for a cancelled request's answer, and
//!   a row is unsure (and kept) exactly when one of its requests' outcomes
//!   is unknown.
//!
//! The ack inbox is kui-core's (its own models are kui-core's
//! `tests/loom_cells.rs`), built on std's lock, which loom does not see.
//! The server's thread pushes it and the UI's thread drains it while they
//! race; neither holds the lock across a loom operation, so the lock never
//! blocks a loom thread, and loom explores the drain before or after each
//! of the server's queue operations. Each start has its own body (its key
//! plus ten times its place among the UI's calls), so each value and each
//! body the handler saw names one request. The handler's calls are futures
//! that answer `10 + body` at their first poll (key 1) or never (key 2); in
//! one model the first call answers at its second poll instead. The
//! server runs `serve`'s rounds (`Server::turn`, then `Server::flush`),
//! with or without the soft cancel's close between two, then drops as
//! the serve's end does, its calls first. The UI makes its starts and
//! cancels, drains the inbox (in the one-row models also once between its
//! second and third call, so a re-arm can meet a row a late answer already
//! marked), and keeps its `Calls` until the threads join; the model drains
//! the rest after.
//!
//! - Two rows (the queue holds all four commands): key 1's start and
//!   cancel, then key 2's. Key 1's cancel meets its answer or its start;
//!   key 2's meets its running call, which a round, the close's drain or
//!   the drop drops.
//! - One row: key 1's start, cancel, start and cancel, so one row carries
//!   two requests and their answers' order shows. With the table's inbox
//!   (three answers), and with an inbox of one, which fills, so the drop's
//!   retry and its losses are reached. A third one-row model has the first
//!   call answer at its second poll, so a cancel can meet its held answer
//!   while the re-arm's answer waits in the slot, and one push carries
//!   both, in request order.
//!
//! The crate compiles only under `cfg(loom)`; the normal test build sees an
//! empty file. It includes `src/sync.rs`, `src/outbox/` and `src/calls.rs`
//! by path, so in this crate `cfg(all(test, loom))` holds and the shim
//! hands the shipped queue loom's atomics; the calls' other imports are the
//! library's own types (`Refused`, `Serve`, `Cancel`, `Sender`). From the
//! workspace root, at the gate's bound:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   cargo test --locked --release -p kui-tokio --test loom_calls
//! ```
//!
//! Beside the properties, each model asserts that the outcomes it exists
//! for were each reached in some interleaving ([`outcomes`]): a model whose
//! threads never meet the close would pass a broken copy of it. One is
//! counted on the server's side: a cancel that found its call's answer
//! held in the slot (`Branch::CancelMetHeld`, through `crate::reached`).
//! Every value answered is the handler's for that request's own body.

#![cfg(loom)]

// The queue's and the calls' own source, compiled into this crate against
// loom. Not every item is used here; the library build checks dead code.
#[allow(dead_code)]
#[path = "../src/sync.rs"]
mod sync;

#[allow(dead_code, unused_imports)]
#[path = "../src/outbox/mod.rs"]
mod outbox;

#[allow(dead_code)]
#[path = "../src/calls.rs"]
mod calls;

/// What `src/calls.rs` imports from `crate::call`: the library's types.
mod call {
    pub(crate) use kui_tokio::{Refused, Serve};
}

use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use calls::{Applied, Calls, Rows, Server, table_sized};
use kui_core::cells::Changes;
use kui_core::inbox::{Budget, Inbox};
use kui_tokio::{Cancel, Failure, Refused, Remote, ReqId, Sender, Serve};
use loom::thread;

/// The library's frame-path check: no thread here is a frame-path thread.
const fn off_frame_path() {}

/// `src/sync.rs` counts the race branches through `crate::reached`: these
/// models count the calls' own (a cancel meeting a held answer) as an
/// outcome, and ignore the queue's.
mod reached {
    use crate::sync::Branch;
    use crate::{Cell, Seen, outcomes};

    thread_local! {
        /// Whether this run's server met a held answer: set at the
        /// meeting, cleared at each run's start ([`crate::model`]). loom
        /// runs the threads on the test's own thread, so the flag is the
        /// run's.
        static MET: Cell<bool> = const { Cell::new(false) };
    }

    pub(crate) fn count(branch: Branch) {
        if branch == Branch::CancelMetHeld {
            MET.with(|met| met.set(true));
            outcomes::count(Seen::CancelMetHeld);
        }
    }

    /// Clear the flag, for a new run.
    pub(crate) fn clear() {
        MET.with(|met| met.set(false));
    }

    /// Whether this run's server met a held answer.
    pub(crate) fn met() -> bool {
        MET.with(Cell::get)
    }
}

/// What a model reached, counted per test.
#[derive(Clone, Copy, Debug)]
enum Seen {
    /// A start refused `Closed`, nothing changed.
    StartRefused,
    /// A cancel refused `Closed`, nothing changed.
    CancelRefused,
    /// A start the server answered `Closed`, unrun.
    StartClosed,
    /// A cancelled call's answer, stale `Lost`: dropped while it ran.
    CancelLost,
    /// A cancelled call's own value, stale.
    CancelValue,
    /// A cancelled start's `Closed`, stale: no handler saw it.
    CancelClosed,
    /// The server's cancel found the call's answer held in its slot.
    CancelMetHeld,
    /// A row the last ack failed `Lost`, pending at the server's end.
    Swept,
    /// The window's drain applied an answer while the threads raced.
    Drained,
    /// A cancelled request's answer the drop lost to a full inbox.
    LostAtDrop,
}

/// The outcomes reached, per test: loom runs a model's threads as
/// coroutines on the test's own thread, so a thread-local count is the
/// test's alone, and loom does not see it.
mod outcomes {
    use super::{Cell, Seen};

    const OUTCOMES: usize = 10;

    thread_local! {
        static COUNTS: Cell<[u64; OUTCOMES]> = const { Cell::new([0; OUTCOMES]) };
    }

    pub(crate) fn count(seen: Seen) {
        COUNTS.with(|counts| {
            let mut all = counts.get();
            all[seen as usize] += 1;
            counts.set(all);
        });
    }

    /// Forget the counts (each test starts with this).
    pub(crate) fn reset() {
        COUNTS.with(|counts| counts.set([0; OUTCOMES]));
    }

    /// Assert every outcome in `outcomes` was reached in some
    /// interleaving.
    #[track_caller]
    pub(crate) fn assert_all(outcomes: &[Seen]) {
        let all = COUNTS.with(Cell::get);
        let missed: Vec<_> = outcomes
            .iter()
            .filter(|seen| all[**seen as usize] == 0)
            .collect();
        assert!(
            missed.is_empty(),
            "never reached: {missed:?} (counts {all:?})"
        );
        // The interleavings per outcome, for the run's record
        // (`--nocapture`).
        println!("outcomes reached: {all:?}");
    }
}

/// A call's future: its body's answer at its first poll, at its second,
/// or never.
enum Answer {
    Now(u32),
    /// Pending at its first poll (the flag records it), its value at the
    /// next.
    Second(bool, u32),
    Never,
}

impl Future for Answer {
    type Output = Result<u32, ()>;

    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        match *self {
            Self::Now(value) => Poll::Ready(Ok(value)),
            Self::Second(ref mut polled, value) => {
                if *polled {
                    Poll::Ready(Ok(value))
                } else {
                    *polled = true;
                    Poll::Pending
                }
            }
            Self::Never => Poll::Pending,
        }
    }
}

type Table = Rows<u32, u32, ()>;
type Acks = Inbox<calls::Ack<u32, ()>>;

/// One UI call and what it returned (a start names its body, whose key is
/// [`key_of`] it, and a cancel only its answer).
#[derive(Debug)]
enum Op {
    /// A start, with its body.
    Start(u32, Result<ReqId, Refused>),
    /// A cancel.
    Cancel(Result<Option<ReqId>, Refused>),
}

/// One model: the table, the UI's calls (a key, and whether it starts or
/// cancels it), after how many of them the UI drains the inbox once more
/// (`ops.len()`: only at the end), whether the server closes between its
/// rounds, and whether the handler's first call answers at its second poll.
struct Setup {
    rows: usize,
    inbox: usize,
    ops: &'static [(u32, bool)],
    drain_at: usize,
    close: bool,
    first_later: bool,
}

/// Two rows: key 1's start and cancel, then key 2's.
const TWO_KEYS: &[(u32, bool)] = &[(1, true), (1, false), (2, true), (2, false)];
/// One row: key 1's start, cancel, start and cancel.
const ONE_KEY: &[(u32, bool)] = &[(1, true), (1, false), (1, true), (1, false)];

/// A body's key: its last digit.
const fn key_of(body: u32) -> u32 {
    body % 10
}

/// The UI's thread: `ops` in order, the first of them at place `at` among
/// the model's calls, each refusal checked to change nothing. A start's
/// body is its key plus ten times its place.
fn ui(
    calls: &mut Calls<u32, u32, u32, ()>,
    rows: &mut Table,
    ops: &[(u32, bool)],
    at: usize,
) -> Vec<Op> {
    let mut log = Vec::new();
    for (place, &(key, start)) in (at..).zip(ops) {
        let before = format!("{rows:?}");
        let op = if start {
            let body = key + 10 * u32::try_from(place).expect("a few calls");
            Op::Start(body, calls.start_in(rows, key, body))
        } else {
            Op::Cancel(calls.cancel_in(rows, key))
        };
        let refused = match &op {
            Op::Start(_, Err(refused)) | Op::Cancel(Err(refused)) => Some(*refused),
            Op::Cancel(Ok(None)) => Some(Refused::Busy),
            _ => None,
        };
        if let Some(refused) = refused {
            assert_eq!(format!("{rows:?}"), before, "{op:?} changed the rows");
            if refused == Refused::Closed {
                outcomes::count(match &op {
                    Op::Start(..) => Seen::StartRefused,
                    Op::Cancel(..) => Seen::CancelRefused,
                });
            }
        }
        log.push(op);
    }
    log
}

/// The server's thread: a round, the close when `close`, a round, then
/// its calls drop and the server drops. Returns the bodies its handler
/// was given.
fn serve(mut server: Server<u32, u32, u32, ()>, setup: &Setup) -> Vec<u32> {
    let (rows, close) = (setup.rows, setup.close);
    let mut seen = Vec::new();
    {
        let mut handler = |_: u32, body: u32| {
            seen.push(body);
            if setup.first_later && seen.len() == 1 {
                Answer::Second(false, 10 + body)
            } else if key_of(body) == 1 {
                Answer::Now(10 + body)
            } else {
                Answer::Never
            }
        };
        let mut works: Pin<Box<[Option<Answer>]>> =
            Box::into_pin((0..rows).map(|_| None).collect());
        let mut cx = Context::from_waker(Waker::noop());
        let opts = Serve::default();
        server.turn(&mut cx, works.as_mut(), &mut handler, opts);
        server.flush(&mut cx);
        if close {
            server.close();
        }
        server.turn(&mut cx, works.as_mut(), &mut handler, opts);
        server.flush(&mut cx);
        drop(works);
    }
    drop(server);
    seen
}

/// Every ack in order, applied to the rows: its request and answer (`None`
/// for the last ack's own, which names none), and whether it was the last.
type Answers = Vec<(ReqId, Option<Result<u32, Failure<()>>>, bool)>;

fn apply_all(acks: &mut Acks, rows: &mut Table) -> Answers {
    let mut answers = Vec::new();
    acks.drain(Budget::UNLIMITED, |ack| {
        let (applied, _) = ack.apply_in(rows);
        let (key, gone) = match applied {
            Applied::Settled(key) => (Some(key), false),
            Applied::Gone(key) => (key, true),
            Applied::Stale { .. } => (None, false),
        };
        let answer = match key {
            Some(key) => match rows.get(key).expect("the settled row") {
                Remote::Ready { req, value } => (*req, Some(Ok(*value))),
                Remote::Failed { req, error, .. } => (*req, Some(Err(error.clone()))),
                other => panic!("settled to {other:?}"),
            },
            None => match ack.late() {
                Some((req, result)) => (req, Some(result.clone())),
                None => (ReqId::NONE, None),
            },
        };
        answers.push((answer.0, answer.1, gone));
    });
    answers
}

/// Whether an outcome is unknown: the call may have had its effect.
fn unknown(answer: &Result<u32, Failure<()>>) -> bool {
    !matches!(
        answer,
        Ok(_) | Err(Failure::Closed | Failure::Full | Failure::Offline | Failure::App(()))
    )
}

/// One model run: the UI's calls against the server's rounds.
fn model(setup: &'static Setup) {
    reached::clear();
    let changes = Changes::new(64, || {});
    let (calls, rows, acks, server) =
        table_sized::<u32, u32, u32, ()>(&changes, setup.rows, setup.inbox);
    let ui = thread::spawn(move || {
        let (mut calls, mut rows, mut acks) = (calls, rows, acks);
        let (first, rest) = setup.ops.split_at(setup.drain_at);
        let mut log = ui(&mut calls, &mut rows, first, 0);
        let mut drained = Vec::new();
        if !rest.is_empty() {
            drained = apply_all(&mut acks, &mut rows);
            log.extend(ui(&mut calls, &mut rows, rest, setup.drain_at));
        }
        drained.extend(apply_all(&mut acks, &mut rows));
        (calls, rows, acks, log, drained)
    });
    let srv = thread::spawn(move || serve(server, setup));
    let (calls, mut rows, mut acks, log, mut answers) = ui.join().expect("the UI's thread");
    let seen = srv.join().expect("the server's thread");
    if !answers.is_empty() {
        outcomes::count(Seen::Drained);
    }
    answers.extend(apply_all(&mut acks, &mut rows));
    drop(calls);
    check(setup, &log, &seen, &answers, &rows);
}

/// The properties, after the threads joined and every ack was applied.
fn check(setup: &Setup, log: &[Op], seen: &[u32], answers: &Answers, rows: &Table) {
    let sent: Vec<(ReqId, u32)> = log
        .iter()
        .filter_map(|op| match op {
            Op::Start(body, Ok(req)) => Some((*req, *body)),
            _ => None,
        })
        .collect();
    let cancelled: Vec<ReqId> = log
        .iter()
        .filter_map(|op| match op {
            Op::Cancel(Ok(Some(req))) => Some(*req),
            _ => None,
        })
        .collect();
    let body_of = |req: ReqId| sent.iter().find(|(r, _)| *r == req).map(|(_, b)| *b);
    for body in seen {
        assert!(
            sent.iter().any(|(_, b)| b == body),
            "the handler ran body {body}, never sent: {log:?}"
        );
    }
    // With an inbox that fills, the drop may lose answers.
    let strict = setup.inbox >= setup.rows * 3;
    // Each answer names a request sent, once; one key's in request order.
    let mut last_of_key: Vec<(u32, ReqId)> = Vec::new();
    for (at, (req, answer, gone)) in answers.iter().enumerate() {
        let Some(answer) = answer else { continue };
        let body = body_of(*req)
            .unwrap_or_else(|| panic!("an answer to {req:?}, never sent: {answers:?} {log:?}"));
        assert!(
            !answers[..at]
                .iter()
                .any(|(r, a, _)| r == req && a.is_some()),
            "{req:?} answered twice: {answers:?}"
        );
        match last_of_key.iter_mut().find(|(key, _)| *key == key_of(body)) {
            Some((_, last)) => {
                assert!(
                    *last < *req,
                    "key {}'s answers out of order: {answers:?}",
                    key_of(body)
                );
                *last = *req;
            }
            None => last_of_key.push((key_of(body), *req)),
        }
        if *answer == Err(Failure::Closed) {
            outcomes::count(Seen::StartClosed);
        }
        if let Ok(value) = answer {
            assert_eq!(*value, 10 + body, "{req:?}'s value: {answers:?}");
        }
        // `Closed` names exactly the requests no handler saw, a cancelled
        // one too; never one it saw. The one other answer for a request no
        // handler saw is the last ack's `Lost` on its row, when the drop
        // lost that start's `Closed` to a full inbox.
        if seen.contains(&body) {
            assert_ne!(
                *answer,
                Err(Failure::Closed),
                "Closed for {req:?}, which ran: {seen:?}"
            );
        } else {
            let swept = *gone && !strict && *answer == Err(Failure::Lost);
            assert!(
                swept || *answer == Err(Failure::Closed),
                "{req:?} never ran: {answers:?}"
            );
        }
    }
    // A cancel that met a held answer kept it. In the held model only the
    // first call can be held (its answer waits a poll; the inbox of three
    // never fills, so the re-arm's answer goes in the round that ran it),
    // so the first request's answer is its own value, read late, never
    // `Lost`.
    if setup.first_later && reached::met() {
        let (first, body) = sent[0];
        let answer = answers
            .iter()
            .find(|(r, a, _)| *r == first && a.is_some())
            .and_then(|(_, a, _)| a.as_ref());
        assert_eq!(
            answer,
            Some(&Ok(10 + body)),
            "the held answer, kept: {answers:?} {log:?}"
        );
    }
    // By count: each `Closed` a request no handler saw, each `Lost` one it
    // saw.
    let count = |want: &Failure<()>| {
        answers
            .iter()
            .filter(|(_, a, _)| a.as_ref().is_some_and(|a| a.as_ref().err() == Some(want)))
            .count()
    };
    assert!(
        count(&Failure::Closed) <= sent.len() - seen.len() && count(&Failure::Lost) <= seen.len(),
        "sent {sent:?}, seen {seen:?}, answers {answers:?}"
    );
    assert!(
        answers.last().is_some_and(|(_, _, gone)| *gone),
        "the last ack came last: {answers:?}"
    );
    // Each request sent: one answer, the last ack's `Lost` on its pending
    // row, or (only with an inbox that fills) none, its row then unsure.
    for (req, body) in &sent {
        let acked = answers
            .iter()
            .filter(|(r, a, _)| r == req && a.is_some())
            .count();
        let row = rows.row(key_of(*body)).expect("its row");
        let swept = matches!(
            row.remote(),
            Remote::Failed { req: r, error: Failure::Lost, .. } if r == req
        ) && acked == 0;
        if swept {
            outcomes::count(Seen::Swept);
        }
        let answered = acked + usize::from(swept);
        if answered == 0 && !strict {
            assert!(
                cancelled.contains(req),
                "{req:?} lost, never cancelled: {answers:?}"
            );
            assert!(
                row.is_unsure(),
                "{req:?}'s answer lost, its row sure: {row:?}"
            );
            outcomes::count(Seen::LostAtDrop);
        } else {
            assert_eq!(
                answered, 1,
                "{req:?}: {answers:?}, rows {rows:?}, log {log:?}"
            );
        }
        if cancelled.contains(req)
            && let Some((_, Some(late), _)) = answers.iter().find(|(r, ..)| r == req)
        {
            outcomes::count(match late {
                Ok(_) => Seen::CancelValue,
                Err(Failure::Closed) => Seen::CancelClosed,
                Err(Failure::Lost) => Seen::CancelLost,
                Err(other) => panic!("{req:?} cancelled, answered {other:?}"),
            });
        }
    }
    check_rows(rows, answers, &sent, log);
}

/// After the last ack no row waits, and a row is unsure exactly when one
/// of its requests' outcomes is unknown (or its answer was lost).
fn check_rows(rows: &Table, answers: &Answers, sent: &[(ReqId, u32)], log: &[Op]) {
    let body_of = |req: ReqId| sent.iter().find(|(r, _)| *r == req).map(|(_, b)| *b);
    for row in rows.iter() {
        let key = row.key();
        let mine = |req: &ReqId| body_of(*req).map(key_of) == Some(key);
        let unknown_answer = answers
            .iter()
            .any(|(r, a, _)| mine(r) && a.as_ref().is_some_and(unknown));
        let swept = matches!(
            row.remote(),
            Remote::Failed {
                error: Failure::Lost,
                ..
            }
        );
        let lost = sent
            .iter()
            .any(|(r, _)| mine(r) && !answers.iter().any(|(a, x, _)| a == r && x.is_some()));
        let want = unknown_answer || swept || lost;
        assert_eq!(row.is_unsure(), want, "{row:?}: {answers:?} {log:?}");
        assert_eq!(
            row.is_kept(),
            want,
            "no row waits after the last ack: {row:?}"
        );
    }
}

/// Two rows, the soft cancel's close between the server's two rounds: a
/// start or cancel after it is refused, one the close's drain takes is
/// answered `Closed` (a start) or drops its call (a cancel).
#[test]
fn starts_and_cancels_racing_the_soft_close() {
    static SETUP: Setup = Setup {
        rows: 2,
        inbox: 6,
        ops: TWO_KEYS,
        drain_at: 4,
        close: true,
        first_later: false,
    };
    outcomes::reset();
    loom::model(|| model(&SETUP));
    outcomes::assert_all(&[
        Seen::StartRefused,
        Seen::CancelRefused,
        Seen::StartClosed,
        Seen::CancelLost,
        Seen::CancelValue,
        Seen::CancelClosed,
        Seen::Swept,
        Seen::Drained,
    ]);
}

/// Two rows, no close before the server's drop (its scope's hard cancel):
/// the drop takes the commands no round took, answering a start `Closed`
/// and a cancelled call `Lost`.
#[test]
fn starts_and_cancels_racing_the_drop() {
    static SETUP: Setup = Setup {
        rows: 2,
        inbox: 6,
        ops: TWO_KEYS,
        drain_at: 4,
        close: false,
        first_later: false,
    };
    outcomes::reset();
    loom::model(|| model(&SETUP));
    outcomes::assert_all(&[
        Seen::StartRefused,
        Seen::CancelRefused,
        Seen::StartClosed,
        Seen::CancelLost,
        Seen::CancelValue,
        Seen::CancelClosed,
        Seen::Swept,
        Seen::Drained,
    ]);
}

/// One row carrying two requests, the table's inbox, the UI draining
/// between them: one row's answers come in request order, each once, and
/// the row ends unsure exactly when one of them is unknown, a re-arm
/// keeping a mark the first request's late answer made.
#[test]
fn one_rows_two_requests_answer_in_order() {
    static SETUP: Setup = Setup {
        rows: 1,
        inbox: 3,
        ops: ONE_KEY,
        drain_at: 2,
        close: false,
        first_later: false,
    };
    outcomes::reset();
    loom::model(|| model(&SETUP));
    outcomes::assert_all(&[
        Seen::StartRefused,
        Seen::StartClosed,
        Seen::CancelLost,
        Seen::CancelValue,
        Seen::CancelClosed,
        Seen::Drained,
    ]);
}

/// One row, an inbox of one: it fills, so the drop's pushes are refused,
/// its retry meets the window's drain, and what it still cannot push is
/// lost; each row that waited for a lost answer ends unsure.
#[test]
fn a_full_inbox_at_the_drop_loses_answers_only_to_an_unsure_row() {
    static SETUP: Setup = Setup {
        rows: 1,
        inbox: 1,
        ops: ONE_KEY,
        drain_at: 2,
        close: false,
        first_later: false,
    };
    outcomes::reset();
    loom::model(|| model(&SETUP));
    outcomes::assert_all(&[
        Seen::CancelValue,
        Seen::CancelClosed,
        Seen::Drained,
        Seen::LostAtDrop,
    ]);
}

/// One row, the table's inbox, the first call answering at its second
/// poll: a cancel can meet its held answer while the re-arm's answer waits
/// in the slot, so one push carries both, and they still come in request
/// order. The model requires that meeting (counted by the server) and a
/// cancelled call's value read late; a run in which a cancel met a held
/// answer must read the first request's own value, never `Lost`.
#[test]
fn one_rows_held_answer_and_its_re_arms_answer_come_in_order() {
    static SETUP: Setup = Setup {
        rows: 1,
        inbox: 3,
        ops: ONE_KEY,
        drain_at: 4,
        close: false,
        first_later: true,
    };
    outcomes::reset();
    loom::model(|| model(&SETUP));
    outcomes::assert_all(&[Seen::CancelMetHeld, Seen::CancelValue, Seen::Drained]);
}
