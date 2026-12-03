//! loom models of the keyed calls (F-609; MT-5, F-603): the UI's
//! `Calls::try_start` and `Calls::cancel` racing the server's take, its
//! closing drain and its drop, over the outbox's queue, under every
//! interleaving up to the preemption bound. What they hold:
//! - a refusal changes nothing: a start or cancel refused for any reason
//!   leaves every row as it was;
//! - every request sent gets exactly one final answer: its own ack
//!   (settling its row, or stale once cancelled), or, for a row still
//!   pending at the server's end, the last ack's `Lost`; no ack names a
//!   request twice, or one never sent;
//! - `Closed` only for a request no handler saw, and no handler sees a
//!   refused start;
//! - after the last ack no row waits for a cancelled request's answer: a
//!   cancelled row is kept exactly when that answer's outcome is unknown.
//!
//! The ack inbox is kui-core's (its own models are kui-core's
//! `tests/loom_cells.rs`). Here only the server's thread pushes it while
//! the threads race, and the model drains it after they join, so its lock
//! is never contended and loom need not see it. The handler's calls are
//! futures that answer at their first poll (key 1) or never (key 2). The
//! server runs `serve`'s rounds (`Server::turn`, then `Server::flush`):
//! one model closes the queue between two rounds, as the scope's soft
//! cancel does, the other does not; then each drops as the serve's end
//! does, its calls first. The UI starts key 1, cancels it, starts key 2
//! and cancels it, on a table of two rows (the queue holds all four), and
//! keeps its `Calls` until the threads join: key 1's cancel meets its
//! answer or its start, key 2's its running call, which a round, the
//! close's drain or the drop drops.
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
//! threads never meet the close would pass a broken copy of it.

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

use calls::{Applied, Calls, Rows, Server, table};
use kui_core::cells::Changes;
use kui_core::inbox::{Budget, Inbox};
use kui_tokio::{Cancel, Failure, Refused, Remote, ReqId, Sender, Serve};
use loom::thread;

/// The library's frame-path check: no thread here is a frame-path thread.
const fn off_frame_path() {}

/// `src/sync.rs` counts the queue's race branches through
/// `crate::reached`; these models count their own outcomes instead.
mod reached {
    pub(crate) const fn count(_: crate::sync::Branch) {}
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
    /// A cancelled call's own answer (its value, or `Closed`), stale.
    CancelLate,
    /// A row the last ack failed `Lost`, pending at the server's end.
    Swept,
}

/// The outcomes reached, per test: loom runs a model's threads as
/// coroutines on the test's own thread, so a thread-local count is the
/// test's alone, and loom does not see it.
mod outcomes {
    use super::{Cell, Seen};

    const OUTCOMES: usize = 6;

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

/// A call's future: its body's answer at its first poll, or never.
enum Answer {
    Now(u32),
    Never,
}

impl Future for Answer {
    type Output = Result<u32, ()>;

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        match *self {
            Self::Now(value) => Poll::Ready(Ok(value)),
            Self::Never => Poll::Pending,
        }
    }
}

type Table = Rows<u32, u32, ()>;

/// One UI call and what it returned (the key is the body, so a start
/// names its body and a cancel only its answer).
#[derive(Debug)]
enum Op {
    /// A start, with its body (and key).
    Start(u32, Result<ReqId, Refused>),
    /// A cancel.
    Cancel(Result<Option<ReqId>, Refused>),
}

/// The UI's thread: key 1's start and cancel, then key 2's (the body names
/// the key), each refusal checked to change nothing.
fn ui(calls: &mut Calls<u32, u32, u32, ()>, rows: &mut Table) -> Vec<Op> {
    let mut log = Vec::new();
    for (key, start) in [(1, true), (1, false), (2, true), (2, false)] {
        let before = format!("{rows:?}");
        let op = if start {
            Op::Start(key, calls.start_in(rows, key, key))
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
fn serve(mut server: Server<u32, u32, u32, ()>, close: bool) -> Vec<u32> {
    let mut seen = Vec::new();
    {
        let mut handler = |_: u32, body: u32| {
            seen.push(body);
            if body == 1 {
                Answer::Now(10 + body)
            } else {
                Answer::Never
            }
        };
        let mut works: Pin<Box<[Option<Answer>]>> = Box::into_pin((0..2).map(|_| None).collect());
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

fn apply_all(acks: &mut Inbox<calls::Ack<u32, ()>>, rows: &mut Table) -> Answers {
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

/// One model: the UI's three calls against the server's rounds, with the
/// soft cancel's close between them when `close`.
fn model(close: bool) {
    let changes = Changes::new(64, || {});
    let (calls, rows, mut acks, server) = table::<u32, u32, u32, ()>(&changes, 2);
    let ui = thread::spawn(move || {
        let (mut calls, mut rows) = (calls, rows);
        let log = ui(&mut calls, &mut rows);
        (calls, rows, log)
    });
    let srv = thread::spawn(move || serve(server, close));
    let (calls, mut rows, log) = ui.join().expect("the UI's thread");
    let seen = srv.join().expect("the server's thread");
    let answers = apply_all(&mut acks, &mut rows);
    drop(calls);

    let sent: Vec<(ReqId, u32)> = log
        .iter()
        .filter_map(|op| match op {
            Op::Start(body, Ok(req)) => Some((*req, *body)),
            _ => None,
        })
        .collect();
    let body_of = |req: ReqId| sent.iter().find(|(r, _)| *r == req).map(|(_, b)| *b);
    for body in &seen {
        assert!(
            sent.iter().any(|(_, b)| b == body),
            "the handler ran body {body}, never sent: {log:?}"
        );
    }
    // Each answer names a request sent, once.
    for (at, (req, answer, _)) in answers.iter().enumerate() {
        let Some(answer) = answer else { continue };
        let body = body_of(*req)
            .unwrap_or_else(|| panic!("an answer to {req:?}, never sent: {answers:?} {log:?}"));
        assert!(
            !answers[..at]
                .iter()
                .any(|(r, a, _)| r == req && a.is_some()),
            "{req:?} answered twice: {answers:?}"
        );
        if *answer == Err(Failure::Closed) {
            assert!(
                !seen.contains(&body),
                "Closed for {req:?}, which ran: {seen:?}"
            );
            outcomes::count(Seen::StartClosed);
        }
    }
    assert!(
        answers.last().is_some_and(|(_, _, gone)| *gone),
        "the last ack came last: {answers:?}"
    );
    // Each request sent: one answer, or the last ack's `Lost` on its row.
    let cancelled: Vec<ReqId> = log
        .iter()
        .filter_map(|op| match op {
            Op::Cancel(Ok(Some(req))) => Some(*req),
            _ => None,
        })
        .collect();
    for (req, body) in &sent {
        let acked = answers
            .iter()
            .filter(|(r, a, _)| r == req && a.is_some())
            .count();
        let row = rows.row(*body).expect("its row");
        let swept = matches!(
            row.remote(),
            Remote::Failed { req: r, error: Failure::Lost, .. } if r == req
        ) && acked == 0;
        if swept {
            outcomes::count(Seen::Swept);
        }
        assert_eq!(
            acked + usize::from(swept),
            1,
            "{req:?}: {answers:?}, rows {rows:?}, log {log:?}"
        );
        if cancelled.contains(req) {
            let late = answers
                .iter()
                .find(|(r, ..)| r == req)
                .and_then(|(_, a, _)| a.clone())
                .expect("a cancelled request's answer");
            let lost = late == Err(Failure::Lost);
            outcomes::count(if lost {
                Seen::CancelLost
            } else {
                Seen::CancelLate
            });
            assert_eq!(
                row.is_kept(),
                lost,
                "a cancelled row kept exactly while its outcome is unknown: {late:?} {row:?}"
            );
        } else {
            let unknown = !matches!(
                row.remote().error(),
                None | Some(Failure::Closed | Failure::Full | Failure::Offline | Failure::App(()))
            );
            assert_eq!(row.is_kept(), unknown, "{row:?}");
        }
    }
}

/// The soft cancel's close between the server's two rounds: a start or
/// cancel after it is refused, one the close's drain takes is answered
/// `Closed` (a start) or drops its call (a cancel).
#[test]
fn starts_and_cancels_racing_the_soft_close() {
    outcomes::reset();
    loom::model(|| model(true));
    outcomes::assert_all(&[
        Seen::StartRefused,
        Seen::CancelRefused,
        Seen::StartClosed,
        Seen::CancelLost,
        Seen::CancelLate,
        Seen::Swept,
    ]);
}

/// No close before the server's drop (its scope's hard cancel): the drop
/// takes the commands no round took, answering a start `Closed` and a
/// cancelled call `Lost`.
#[test]
fn starts_and_cancels_racing_the_drop() {
    outcomes::reset();
    loom::model(|| model(false));
    outcomes::assert_all(&[
        Seen::StartRefused,
        Seen::CancelRefused,
        Seen::StartClosed,
        Seen::CancelLost,
        Seen::CancelLate,
        Seen::Swept,
    ]);
}
