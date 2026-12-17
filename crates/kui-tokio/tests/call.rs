//! Calls (k-design §6's `Remote` and `Call` rows, R3, R8, R13.5), each in a
//! headless window (`Harness`) whose state owns the remote, the call, the
//! reply inbox and the scope that serves it, on a real multi-thread runtime.
//!
//! - A start is pending in its own frame, and settles on a later one; a
//!   refresh keeps the last value; `try_start` refuses while pending.
//! - A search superseded five times shows the last result, with one run in
//!   flight at a time and never a `Full`: each superseded run is dropped,
//!   never run out.
//! - Two replies that land before the window applies either keep the newer.
//! - `cancel` with a run in flight (and maybe one unread) leaves nothing
//!   pending, restores the value shown, and drops the run.
//! - A stale reply marks nothing; an applied one leaves the value it
//!   displaced in the pooled reply.
//! - A panicking handler answers `Lost`, and so does a server that ends
//!   with a request unread, or whose superseded run panics as it drops; a
//!   timeout `TimedOut`; a server that has gone refuses the next start
//!   `Closed`, changing nothing (F-603: the remote keeps its `Lost` or its
//!   value; F-609: so does a cancel, its run's `Lost` still landing); a
//!   server with no timeout needs no time driver.
//! - B6: removing the state drops every reply payload (no task holds one).
//! - B1, the wedged runtime: with the runtime's one worker held, 300 frames
//!   each send and start, every refusal comes back in its own frame, and the
//!   scope's drop returns at once.
//! - F-497: a start inside a frame holds its parked server's wake until the
//!   frame's scope ends; a call made with `direct_wake` wakes it at once.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::phase::{Config, StateId, Untracked};
use kui_tokio::outbox::{self, Rejected};
use kui_tokio::{Call, Failure, Refused, Remote, Reply, ReqId, Scope, Serve};
use kui_types::FramePath;
use timing::{MUST_COME, Running, Ticker, recv, settle, strict};

mod timing;

/// What removing a state may take, in counted time, on any run: far above
/// the strict run's wall bound, far below a wait on the wedged runtime,
/// which never ends.
const LOOSE: Duration = Duration::from_secs(2);

type Found = Remote<String, String>;

kui_core::state! {
    /// A search box's state: the remote a view reads, its call and the
    /// scope that serves it.
    struct Search {
        found: Local<Found>,
        call: Untracked<Call<String, String, String>>,
        tasks: Untracked<Scope>,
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

/// A window whose `Search` state serves `handler` on `runtime`.
fn window<F, Fut>(
    runtime: &tokio::runtime::Runtime,
    opts: Serve,
    handler: F,
) -> (Harness, StateId<Search>)
where
    F: FnMut(String) -> Fut + Send + 'static,
    Fut: Future<Output = Result<String, String>> + Send + 'static,
{
    window_with(runtime, opts, false, handler)
}

/// [`window`], its call made with `direct_wake` when `direct`.
fn window_with<F, Fut>(
    runtime: &tokio::runtime::Runtime,
    opts: Serve,
    direct: bool,
    handler: F,
) -> (Harness, StateId<Search>)
where
    F: FnMut(String) -> Fut + Send + 'static,
    Fut: Future<Output = Result<String, String>> + Send + 'static,
{
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let st = harness.edit(|lease| {
        let (call, replies, server) = kui_tokio::call(lease.changes());
        let call = if direct { call.direct_wake() } else { call };
        let mut tasks = Scope::new(runtime.handle());
        tasks
            .spawn(move |cancel| server.serve(cancel, opts, handler))
            .expect("an open scope");
        let st = lease.insert_state(|cx| Search {
            found: cx.local(Remote::Idle),
            call: Untracked::new(call),
            tasks: Untracked::new(tasks),
        });
        lease.own_inbox(replies, st, |s: &mut Search, marks, reply| {
            reply.apply(&mut s.found, marks);
        });
        st
    });
    harness.step();
    (harness, st)
}

/// An echo, `body!`.
async fn echo(body: String) -> Result<String, String> {
    Ok(format!("{body}!"))
}

fn start(harness: &mut Harness, st: StateId<Search>, body: &str) -> Result<ReqId, Refused> {
    harness
        .edit(|lease| {
            lease.update(st, |s, marks| {
                s.call.get_mut().start(&mut s.found, marks, body.to_owned())
            })
        })
        .expect("the state")
}

fn try_start(harness: &mut Harness, st: StateId<Search>, body: &str) -> Result<ReqId, Refused> {
    harness
        .edit(|lease| {
            lease.update(st, |s, marks| {
                s.call
                    .get_mut()
                    .try_start(&mut s.found, marks, body.to_owned())
            })
        })
        .expect("the state")
}

fn found(harness: &mut Harness, st: StateId<Search>) -> Found {
    let lease = harness.core_mut().lease();
    lease
        .state(st)
        .expect("the state")
        .found
        .get(&lease)
        .clone()
}

/// Step the window until its remote is not pending.
fn settled(harness: &mut Harness, st: StateId<Search>) -> Found {
    let mut running = Running::new();
    loop {
        harness.step();
        let now = found(harness, st);
        if !now.is_pending() {
            return now;
        }
        assert!(running.poll() < MUST_COME, "still pending: {now:?}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn ready(req: u64, value: &str) -> Found {
    Remote::Ready {
        req: ReqId::new(req),
        value: value.to_owned(),
    }
}

/// Sends `()` when dropped: a run's future, or a payload, has gone.
struct Canary(mpsc::Sender<()>);

impl Drop for Canary {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[test]
fn a_start_is_pending_in_its_frame_and_settles_on_a_later_one() {
    let runtime = workers(2);
    let (mut harness, st) = window(&runtime, Serve::default(), echo);
    assert_eq!(try_start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    assert_eq!(
        found(&mut harness, st),
        Remote::Pending {
            req: ReqId::new(1),
            last: None,
            error: None,
        },
        "pending in the frame that started it"
    );
    assert_eq!(settled(&mut harness, st), ready(1, "a!"));
    // A refresh keeps the value shown until the new one lands.
    assert_eq!(try_start(&mut harness, st, "b"), Ok(ReqId::new(2)));
    assert_eq!(
        found(&mut harness, st).value().map(String::as_str),
        Some("a!")
    );
    assert_eq!(settled(&mut harness, st), ready(2, "b!"));
}

#[test]
fn try_start_refuses_while_a_request_is_pending() {
    let runtime = workers(2);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let open = Arc::clone(&gate);
    let (mut harness, st) = window(&runtime, Serve::default(), move |body| {
        let gate = Arc::clone(&gate);
        async move {
            let _permit = gate.acquire().await.expect("an open gate");
            Ok(format!("{body}!"))
        }
    });
    assert_eq!(try_start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    assert_eq!(try_start(&mut harness, st, "b"), Err(Refused::Busy));
    assert_eq!(
        found(&mut harness, st).pending(),
        Some(ReqId::new(1)),
        "a refusal changes nothing"
    );
    open.add_permits(1);
    assert_eq!(settled(&mut harness, st), ready(1, "a!"));
}

/// A press on a Retry key keeps its request by the remote's edit count
/// (kui-widgets' Request), so only a start or the end of a request moves
/// it: a cancel with nothing pending, a busy check and a frame while the
/// request is pending make no edit.
#[test]
fn only_a_start_or_an_end_moves_the_remotes_edit_count() {
    let runtime = workers(2);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let open = Arc::clone(&gate);
    let (mut harness, st) = window(&runtime, Serve::default(), move |body| {
        let gate = Arc::clone(&gate);
        async move {
            let _permit = gate.acquire().await.expect("an open gate");
            Ok(format!("{body}!"))
        }
    });
    let count = |harness: &mut Harness| {
        let lease = harness.core_mut().lease();
        lease.state(st).expect("the state").found.revision(&lease)
    };
    let cancel = |harness: &mut Harness| {
        harness
            .edit(|lease| lease.update(st, |s, marks| s.call.get_mut().cancel(&mut s.found, marks)))
    };
    let idle = count(&mut harness);
    assert_eq!(cancel(&mut harness), Some(Ok(None)));
    assert_eq!(count(&mut harness), idle, "nothing to cancel: no edit");
    assert_eq!(try_start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    let begun = count(&mut harness);
    assert_eq!(begun, idle.wrapping_add(1), "a start is one edit");
    assert_eq!(try_start(&mut harness, st, "b"), Err(Refused::Busy));
    harness.step();
    assert_eq!(count(&mut harness), begun, "a busy check and a frame: none");
    assert_eq!(cancel(&mut harness), Some(Ok(Some(ReqId::new(1)))));
    assert_eq!(
        count(&mut harness),
        begun.wrapping_add(1),
        "a cancel ends it in one"
    );
    open.add_permits(1);
}

/// A run's guard: counts the runs alive at once, and the most there were.
struct Live(Arc<(AtomicUsize, AtomicUsize)>);

impl Live {
    fn enter(counts: &Arc<(AtomicUsize, AtomicUsize)>) -> Self {
        let now = counts.0.fetch_add(1, Ordering::SeqCst) + 1;
        counts.1.fetch_max(now, Ordering::SeqCst);
        Self(Arc::clone(counts))
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[test]
fn a_search_superseded_five_times_shows_the_last_result_and_never_fails_full() {
    let runtime = workers(2);
    let counts = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
    let runs = Arc::clone(&counts);
    // Only the last search ever answers: a run left to finish would hang.
    let (mut harness, st) = window(&runtime, Serve::default(), move |body| {
        let runs = Arc::clone(&runs);
        async move {
            let _live = Live::enter(&runs);
            if body != "abcdef" {
                std::future::pending::<()>().await;
            }
            Ok(format!("{body}!"))
        }
    });
    for (n, typed) in ["a", "ab", "abc", "abcd", "abcde", "abcdef"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(start(&mut harness, st, typed), Ok(ReqId::new(n as u64 + 1)));
        harness.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(settled(&mut harness, st), ready(6, "abcdef!"));
    assert_eq!(
        counts.1.load(Ordering::SeqCst),
        1,
        "one run in flight at a time"
    );
    assert_eq!(counts.0.load(Ordering::SeqCst), 0, "every run has ended");
}

/// The reply inbox holds one reply: a second that lands before the window
/// applies the first folds into it, and the newer request's is kept, so the
/// remote settles on the request it waits for. Each reply is pushed by the
/// end of the server's turn that answered it, which [`settle`] waits for.
#[test]
fn two_replies_before_an_apply_keep_the_newer() {
    let runtime = workers(2);
    let (answering, answers) = mpsc::channel();
    let (mut harness, st) = window(&runtime, Serve::default(), move |body: String| {
        let answering = answering.clone();
        async move {
            let _ = answering.send(());
            Ok(format!("{body}!"))
        }
    });
    // No step between the starts, so neither reply is applied.
    assert_eq!(start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    recv(&answers).expect("the first run");
    settle(&runtime);
    assert_eq!(start(&mut harness, st, "b"), Ok(ReqId::new(2)));
    recv(&answers).expect("the second run");
    settle(&runtime);
    assert_eq!(settled(&mut harness, st), ready(2, "b!"));
}

#[test]
fn cancel_drops_the_run_in_flight_and_restores_the_value_shown() {
    let runtime = workers(2);
    let counts = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
    let runs = Arc::clone(&counts);
    let (started, run_started) = mpsc::channel();
    let (mut harness, st) = window(&runtime, Serve::default(), move |body| {
        let runs = Arc::clone(&runs);
        let started = started.clone();
        async move {
            if body == "slow" {
                let _live = Live::enter(&runs);
                let _ = started.send(());
                std::future::pending::<()>().await;
            }
            Ok(format!("{body}!"))
        }
    });
    let alive = || counts.0.load(Ordering::SeqCst);
    assert_eq!(try_start(&mut harness, st, "x"), Ok(ReqId::new(1)));
    assert_eq!(settled(&mut harness, st), ready(1, "x!"));
    assert_eq!(start(&mut harness, st, "slow"), Ok(ReqId::new(2)));
    recv(&run_started).expect("the slow run started");
    // One in flight, and a second set beside it: unread at the cancel, or
    // taken (it then supersedes the first, and runs until the cancel).
    assert_eq!(start(&mut harness, st, "slow"), Ok(ReqId::new(3)));
    let cancelled = harness
        .edit(|lease| lease.update(st, |s, marks| s.call.get_mut().cancel(&mut s.found, marks)));
    assert_eq!(cancelled, Some(Ok(Some(ReqId::new(3)))));
    assert_eq!(
        found(&mut harness, st),
        ready(3, "x!"),
        "nothing pending, the value shown kept"
    );
    // A run that took request 3 just as the cancel landed entered in the
    // turn that took it, and a later turn drops it: wait for any turn in
    // progress, then for no run alive, then for the turn that dropped the
    // last; then none may be alive, and the frames apply what came.
    settle(&runtime);
    let mut running = Running::new();
    while alive() > 0 {
        assert!(running.poll() < MUST_COME, "a run outlived the cancel");
        std::thread::sleep(Duration::from_millis(1));
    }
    settle(&runtime);
    for _ in 0..20 {
        harness.step();
    }
    assert_eq!(alive(), 0, "every run the server started has dropped");
    assert_eq!(
        found(&mut harness, st),
        ready(3, "x!"),
        "no late reply landed"
    );
    // The server serves on.
    assert_eq!(try_start(&mut harness, st, "y"), Ok(ReqId::new(4)));
    assert_eq!(settled(&mut harness, st), ready(4, "y!"));
}

kui_core::state! {
    /// A remote alone, for the reply's apply.
    struct Only { found: Local<Found> }
}

#[test]
fn a_stale_reply_marks_nothing_and_an_applied_one_keeps_what_it_displaced() {
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let st = harness.edit(|lease| {
        lease.insert_state(|cx| Only {
            found: cx.local(ready(1, "old")),
        })
    });
    let revision = |harness: &mut Harness| {
        let lease = harness.core_mut().lease();
        lease.state(st).expect("the state").found.revision(&lease)
    };
    harness.edit(|lease| {
        lease.update(st, |s, marks| {
            s.found.edit(marks, |r| r.begin(ReqId::new(2)))
        });
    });
    let before = revision(&mut harness);
    let mut stale = Reply {
        req: ReqId::new(1),
        result: Some(Ok("late".to_owned())),
    };
    let applied =
        harness.edit(|lease| lease.update(st, |s, marks| stale.apply(&mut s.found, marks)));
    assert_eq!(applied, Some(false));
    assert_eq!(
        revision(&mut harness),
        before,
        "a stale reply marks nothing"
    );
    assert_eq!(
        stale.result,
        Some(Ok("late".to_owned())),
        "and keeps its result"
    );
    let mut fresh = Reply {
        req: ReqId::new(2),
        result: Some(Ok("new".to_owned())),
    };
    let applied =
        harness.edit(|lease| lease.update(st, |s, marks| fresh.apply(&mut s.found, marks)));
    assert_eq!(applied, Some(true));
    assert_eq!(revision(&mut harness), before.wrapping_add(1));
    assert_eq!(
        fresh.result,
        Some(Ok("old".to_owned())),
        "the displaced value stays in the pooled reply"
    );
    let lease = harness.core_mut().lease();
    assert_eq!(
        lease.state(st).expect("the state").found.get(&lease),
        &ready(2, "new")
    );
}

#[test]
fn a_panicking_handler_answers_lost_and_the_next_start_is_refused_closed() {
    let runtime = workers(2);
    let (mut harness, st) = window(&runtime, Serve::default(), |body: String| async move {
        assert!(body != "panic", "the handler panics, as asked");
        Ok(body)
    });
    assert_eq!(try_start(&mut harness, st, "panic"), Ok(ReqId::new(1)));
    let lost = settled(&mut harness, st);
    assert_eq!(lost.error(), Some(&Failure::Lost), "{lost:?}");
    // F-603: the refusal changes nothing: the remote keeps its `Lost`, so
    // it never reads "never sent" for a request that may have gone out.
    assert_eq!(try_start(&mut harness, st, "b"), Err(Refused::Closed));
    assert_eq!(found(&mut harness, st), lost);
    assert_eq!(start(&mut harness, st, "c"), Err(Refused::Closed));
    assert_eq!(found(&mut harness, st), lost);
    let with = harness
        .edit(|lease| {
            lease.update(st, |s, marks| {
                s.call
                    .get_mut()
                    .start_with(&mut s.found, marks, |body| "d".clone_into(body))
            })
        })
        .expect("the state");
    assert_eq!(with, Err(Refused::Closed));
    assert_eq!(found(&mut harness, st), lost);
    // F-615: a refused start uses up no request id (`start`, `try_start`
    // and `start_with` alike).
    let call = harness.edit(|lease| {
        let s = lease.state(st).expect("the state");
        format!("{:?}", s.call.get(lease))
    });
    assert_eq!(
        call, "Call { stamped: 1, .. }",
        "only the sent start stamped"
    );
}

/// Panics when dropped, unless already unwinding.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        // Unwinding already, it stays quiet: a second panic would abort.
        assert!(
            std::thread::panicking(),
            "the superseded run's drop panics, as asked"
        );
    }
}

/// A superseded run whose future panics as it drops ends the server's task
/// after the superseding request was taken: the server's drop answers that
/// request `Lost`, so the remote does not wait for ever.
#[test]
fn a_superseded_run_that_panics_as_it_drops_answers_the_new_request_lost() {
    let runtime = workers(2);
    let (started, run_started) = mpsc::channel();
    let (mut harness, st) = window(&runtime, Serve::default(), move |body| {
        let started = started.clone();
        async move {
            if body == "a" {
                let _bomb = Bomb;
                let _ = started.send(());
                std::future::pending::<()>().await;
            }
            Ok(format!("{body}!"))
        }
    });
    assert_eq!(start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    recv(&run_started).expect("run a started");
    assert_eq!(start(&mut harness, st, "b"), Ok(ReqId::new(2)));
    assert_eq!(
        settled(&mut harness, st),
        Remote::Failed {
            req: ReqId::new(2),
            error: Failure::Lost,
            last: None
        }
    );
    assert_eq!(try_start(&mut harness, st, "c"), Err(Refused::Closed));
}

/// The server's task ends before it reads the request (the runtime's one
/// worker is held until the scope is cancelled): its drop answers `Lost`.
#[test]
fn a_request_unread_when_the_server_ends_is_answered_lost() {
    let runtime = workers(1);
    let (release, gate) = mpsc::channel::<()>();
    let (started, worker_started) = mpsc::channel();
    runtime.spawn(async move {
        let _ = started.send(());
        let _ = gate.recv();
    });
    recv(&worker_started).expect("the worker is held");
    let (mut harness, st) = window(&runtime, Serve::default(), echo);
    assert_eq!(try_start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    harness.edit(|lease| {
        lease.update(st, |s, _| s.tasks.get_mut().cancel());
    });
    let _ = release.send(());
    assert_eq!(
        settled(&mut harness, st),
        Remote::Failed {
            req: ReqId::new(1),
            error: Failure::Lost,
            last: None
        }
    );
}

/// F-609: a cancel after the server has gone is refused `Closed` and
/// changes nothing. The server ends with the request unread (the worker
/// held until the scope is cancelled), and its drop answers `Lost`; the
/// remote stays pending through the refused cancel, so that `Lost` settles
/// it, never stale.
#[test]
fn a_cancel_after_the_server_has_gone_is_refused_closed_and_its_lost_lands() {
    let runtime = workers(1);
    let (release, gate) = mpsc::channel::<()>();
    let (started, worker_started) = mpsc::channel();
    runtime.spawn(async move {
        let _ = started.send(());
        let _ = gate.recv();
    });
    recv(&worker_started).expect("the worker is held");
    let (mut harness, st) = window(&runtime, Serve::default(), echo);
    assert_eq!(try_start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    harness.edit(|lease| {
        lease.update(st, |s, _| s.tasks.get_mut().cancel());
    });
    let _ = release.send(());
    let mut running = Running::new();
    while harness.edit(|lease| {
        let s = lease.state(st).expect("the state");
        s.tasks.get(lease).live()
    }) > 0
    {
        assert!(running.poll() < MUST_COME, "the server's task lived on");
        std::thread::sleep(Duration::from_millis(1));
    }
    let before = revision(&mut harness, st);
    let cancelled = harness
        .edit(|lease| lease.update(st, |s, marks| s.call.get_mut().cancel(&mut s.found, marks)));
    assert_eq!(cancelled, Some(Err(Refused::Closed)));
    assert_eq!(
        found(&mut harness, st),
        Remote::Pending {
            req: ReqId::new(1),
            last: None,
            error: None,
        },
        "nothing changed"
    );
    assert_eq!(revision(&mut harness, st), before, "nothing marked");
    assert_eq!(
        settled(&mut harness, st),
        Remote::Failed {
            req: ReqId::new(1),
            error: Failure::Lost,
            last: None
        }
    );
}

/// A read started after the server has gone, while a request is pending,
/// is refused `Closed` and leaves the remote pending: the server's last
/// answer to that request (here the drop's `Lost`) settles it, never stale.
#[test]
fn a_read_started_after_the_server_has_gone_leaves_a_pending_request_for_its_answer() {
    let runtime = workers(1);
    let (release, gate) = mpsc::channel::<()>();
    let (started, worker_started) = mpsc::channel();
    runtime.spawn(async move {
        let _ = started.send(());
        let _ = gate.recv();
    });
    recv(&worker_started).expect("the worker is held");
    let (mut harness, st) = window(&runtime, Serve::default(), echo);
    assert_eq!(try_start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    harness.edit(|lease| {
        lease.update(st, |s, _| s.tasks.get_mut().cancel());
    });
    let _ = release.send(());
    let mut running = Running::new();
    while harness.edit(|lease| {
        let s = lease.state(st).expect("the state");
        s.tasks.get(lease).live()
    }) > 0
    {
        assert!(running.poll() < MUST_COME, "the server's task lived on");
        std::thread::sleep(Duration::from_millis(1));
    }
    let before = revision(&mut harness, st);
    let refused = harness
        .edit(|lease| {
            lease.update(st, |s, marks| {
                s.call
                    .get_mut()
                    .start_or_fail(&mut s.found, marks, "b".to_owned())
            })
        })
        .expect("the state");
    assert_eq!(refused, Err(Refused::Closed));
    assert_eq!(
        found(&mut harness, st),
        Remote::Pending {
            req: ReqId::new(1),
            last: None,
            error: None,
        },
        "the pending request stays pending"
    );
    assert_eq!(revision(&mut harness, st), before, "nothing marked");
    assert_eq!(
        settled(&mut harness, st),
        Remote::Failed {
            req: ReqId::new(1),
            error: Failure::Lost,
            last: None
        }
    );
}

/// The remote's revision.
fn revision(harness: &mut Harness, st: StateId<Search>) -> u32 {
    let lease = harness.core_mut().lease();
    lease.state(st).expect("the state").found.revision(&lease)
}

/// A cancel marks the remote only when it cancels: `Ok(Some)` once, then
/// `Ok(None)` (nothing pending) marks nothing.
#[test]
fn a_cancel_marks_the_remote_only_when_it_cancels() {
    let runtime = workers(1);
    let (mut harness, st) = window(&runtime, Serve::default(), |_: String| async {
        std::future::pending::<Result<String, String>>().await
    });
    assert_eq!(try_start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    for (want, marked) in [(Some(Ok(Some(ReqId::new(1)))), 1), (Some(Ok(None)), 0)] {
        let before = revision(&mut harness, st);
        let cancelled = harness.edit(|lease| {
            lease.update(st, |s, marks| s.call.get_mut().cancel(&mut s.found, marks))
        });
        assert_eq!(cancelled, want);
        assert_eq!(
            revision(&mut harness, st),
            before.wrapping_add(marked),
            "{want:?}"
        );
    }
}

#[test]
fn no_answer_within_the_timeout_fails_timed_out_and_the_server_serves_on() {
    let runtime = workers(2);
    let opts = Serve::default().timeout(Duration::from_millis(50));
    let (mut harness, st) = window(&runtime, opts, |body: String| async move {
        if body == "never" {
            std::future::pending::<()>().await;
        }
        Ok(format!("{body}!"))
    });
    assert_eq!(try_start(&mut harness, st, "never"), Ok(ReqId::new(1)));
    assert_eq!(settled(&mut harness, st).error(), Some(&Failure::TimedOut));
    assert_eq!(try_start(&mut harness, st, "b"), Ok(ReqId::new(2)));
    assert_eq!(settled(&mut harness, st), ready(2, "b!"));
}

/// F11: a server with no timeout runs on a runtime with no time driver.
#[test]
fn a_server_with_no_timeout_needs_no_time_driver() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .build()
        .expect("a runtime with no driver");
    let (mut harness, st) = window(&runtime, Serve::default(), echo);
    assert_eq!(try_start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    assert_eq!(settled(&mut harness, st), ready(1, "a!"));
}

#[test]
fn a_server_that_has_gone_refuses_the_next_start_closed_changing_nothing() {
    let runtime = workers(2);
    let (mut harness, st) = window(&runtime, Serve::default(), echo);
    assert_eq!(try_start(&mut harness, st, "a"), Ok(ReqId::new(1)));
    assert_eq!(settled(&mut harness, st), ready(1, "a!"));
    harness.edit(|lease| {
        lease.update(st, |s, _| s.tasks.get_mut().cancel());
    });
    let mut running = Running::new();
    while harness.edit(|lease| {
        let s = lease.state(st).expect("the state");
        s.tasks.get(lease).live()
    }) > 0
    {
        assert!(running.poll() < MUST_COME, "the server's task lived on");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(try_start(&mut harness, st, "b"), Err(Refused::Closed));
    assert_eq!(
        found(&mut harness, st),
        ready(1, "a!"),
        "a refused start changes nothing"
    );
    assert_eq!(start(&mut harness, st, "b"), Err(Refused::Closed));
    assert_eq!(found(&mut harness, st), ready(1, "a!"), "nor does start");
    // A read's start: the remote fails Closed, keeping the value shown, so
    // a Retry on a stopped service shows the failure again.
    let failed = harness
        .edit(|lease| {
            lease.update(st, |s, marks| {
                s.call
                    .get_mut()
                    .start_or_fail(&mut s.found, marks, "c".to_owned())
            })
        })
        .expect("the state");
    assert_eq!(failed, Err(Refused::Closed));
    let Remote::Failed { error, last, .. } = found(&mut harness, st) else {
        panic!("failed");
    };
    assert_eq!((error, last), (Failure::Closed, Some("a!".to_owned())));
}

/// A reply payload that counts its drops.
struct Counted {
    _canary: Canary,
}

kui_core::state! {
    /// A remote whose values count their drops.
    struct Counting {
        got: Local<Remote<Counted, ()>>,
        call: Untracked<Call<u32, Counted, ()>>,
        tasks: Untracked<Scope>,
    }
}

/// B6: after `remove_state`, every reply payload made has dropped: the
/// remote's, the pooled replies', and the server's spare, so no task holds
/// a reply or an inbox end.
#[test]
fn removing_the_state_drops_every_reply_payload() {
    let runtime = workers(2);
    let made = Arc::new(AtomicUsize::new(0));
    let (dropped, drops) = mpsc::channel();
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let st = harness.edit(|lease| {
        let (call, replies, server) = kui_tokio::call(lease.changes());
        let mut tasks = Scope::new(runtime.handle());
        let made = Arc::clone(&made);
        tasks
            .spawn(move |cancel| {
                server.serve(cancel, Serve::default(), move |n: u32| {
                    made.fetch_add(1, Ordering::SeqCst);
                    let value = Counted {
                        _canary: Canary(dropped.clone()),
                    };
                    async move {
                        if n == 0 {
                            std::future::pending::<()>().await;
                        }
                        Ok(value)
                    }
                })
            })
            .expect("an open scope");
        let st = lease.insert_state(|cx| Counting {
            got: cx.local(Remote::Idle),
            call: Untracked::new(call),
            tasks: Untracked::new(tasks),
        });
        lease.own_inbox(replies, st, |s: &mut Counting, marks, reply| {
            reply.apply(&mut s.got, marks);
        });
        st
    });
    let pending = |harness: &mut Harness| {
        let lease = harness.core_mut().lease();
        lease
            .state(st)
            .expect("the state")
            .got
            .get(&lease)
            .is_pending()
    };
    // Five answered (each displacing the last), then one in flight.
    for n in 1..=6_u32 {
        let body = if n == 6 { 0 } else { n };
        harness.edit(|lease| {
            lease.update(st, |s, marks| {
                s.call
                    .get_mut()
                    .try_start(&mut s.got, marks, body)
                    .expect("sent");
            });
        });
        let mut running = Running::new();
        while n < 6 && pending(&mut harness) {
            assert!(running.poll() < MUST_COME, "request {n} still pending");
            harness.step();
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let mut running = Running::new();
    while made.load(Ordering::SeqCst) < 6 {
        assert!(running.poll() < MUST_COME, "the last run never started");
        std::thread::sleep(Duration::from_millis(1));
    }
    harness.edit(|lease| assert!(lease.remove_state(st)));
    for n in 0..6 {
        recv(&drops).unwrap_or_else(|_| panic!("only {n} of 6 payloads dropped"));
    }
}

kui_core::state! {
    /// The wedged runtime's state: an order queue and a call beside it.
    struct Wedged {
        found: Local<Found>,
        orders: Untracked<outbox::Queue<u32>>,
        call: Untracked<Call<String, String, String>>,
        tasks: Untracked<Scope>,
    }
}

/// B1 (R8): the runtime's one worker is held, so no task runs. 300 frames
/// on a thread marked `Ui`, each sending an order and starting a call: the
/// first four orders land and the rest are refused `Full`, the first start
/// is pending and the rest are refused `Busy`, each in its own frame; every
/// step returns, and removing the state returns at once: within 100 ms on
/// the timing check's strict run, and within [`LOOSE`] in counted time,
/// which a stop of the machine does not run out, on every run.
#[test]
fn a_wedged_runtime_never_stalls_the_ui() {
    let runtime = workers(1);
    let (release, gate) = mpsc::channel::<()>();
    let (started, worker_started) = mpsc::channel();
    runtime.spawn(async move {
        let _ = started.send(());
        let _ = gate.recv();
    });
    recv(&worker_started).expect("the worker is held");
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let st = harness.edit(|lease| {
        let (call, replies, server) = kui_tokio::call(lease.changes());
        let (orders, mut orders_rx) = outbox::queue::<u32>(4);
        let mut tasks = Scope::new(runtime.handle());
        tasks
            .spawn(move |cancel| server.serve(cancel, Serve::default(), echo))
            .expect("an open scope");
        tasks
            .spawn(move |_| async move { while orders_rx.recv().await.is_some() {} })
            .expect("an open scope");
        let st = lease.insert_state(|cx| Wedged {
            found: cx.local(Remote::Idle),
            orders: Untracked::new(orders),
            call: Untracked::new(call),
            tasks: Untracked::new(tasks),
        });
        lease.own_inbox(replies, st, |s: &mut Wedged, marks, reply| {
            reply.apply(&mut s.found, marks);
        });
        st
    });
    let ui = FramePath::Ui.enter();
    for frame in 0..300_u32 {
        let (sent, started) = harness
            .edit(|lease| {
                lease.update(st, |s, marks| {
                    let sent = s.orders.get_mut().try_send(frame);
                    let started = s.call.get_mut().try_start(&mut s.found, marks, "q".into());
                    (sent, started)
                })
            })
            .expect("the state");
        if frame < 4 {
            assert_eq!(sent, Ok(()), "frame {frame}");
        } else {
            assert_eq!(sent, Err(Rejected::Full(frame)), "frame {frame}");
        }
        if frame == 0 {
            assert_eq!(started, Ok(ReqId::new(1)));
        } else {
            assert_eq!(started, Err(Refused::Busy), "frame {frame}");
        }
        harness.step();
    }
    let ticker = Ticker::start();
    let removed = Instant::now();
    harness.edit(|lease| assert!(lease.remove_state(st)));
    let counted = ticker.now();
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
/// its parked server's wake until the scope ends, so the server does not
/// run before; a call made with `direct_wake` wakes its server inside the
/// frame, holding nothing.
#[test]
fn a_start_in_a_frame_holds_the_servers_wake_unless_the_call_is_direct() {
    let runtime = workers(1);
    for direct in [false, true] {
        let mut attempt = 0_u32;
        loop {
            attempt += 1;
            let runs = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&runs);
            let (mut harness, st) = window_with(&runtime, Serve::default(), direct, move |body| {
                counted.fetch_add(1, Ordering::SeqCst);
                echo(body)
            });
            // Let the server park on its request slot; longer on each try.
            std::thread::sleep(Duration::from_millis(50) * attempt);
            let before = kui_types::wake_defer::counts();
            let frame = kui_types::wake_defer::scope();
            assert_eq!(try_start(&mut harness, st, "a"), Ok(ReqId::new(1)));
            let held = kui_types::wake_defer::counts().held;
            if !direct && held == 0 {
                // The server had not parked yet (a loaded machine): the start
                // found it awake, so nothing was held. Try again.
                drop(frame);
                assert_eq!(settled(&mut harness, st), ready(1, "a!"));
                assert!(attempt < 5, "the server never parked in {attempt} tries");
                continue;
            }
            if direct {
                assert_eq!(held, 0, "a direct call holds nothing");
                let mut running = Running::new();
                while runs.load(Ordering::SeqCst) == 0 {
                    assert!(running.poll() < MUST_COME, "the direct start never ran");
                    std::thread::sleep(Duration::from_millis(1));
                }
            } else {
                assert_eq!(held, 1, "the server's wake is held");
                std::thread::sleep(Duration::from_millis(20));
                assert_eq!(runs.load(Ordering::SeqCst), 0, "the server is parked");
            }
            drop(frame);
            assert_eq!(settled(&mut harness, st), ready(1, "a!"));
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
