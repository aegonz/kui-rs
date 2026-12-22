//! Scopes end their tasks (k-design §6 B5, R4, R8, R13.6, R13.7): with the
//! state that owns them, with a parent's cancel or close, at a grace's end,
//! and with a window's close; a cancelled scope refuses new tasks; a close
//! is bounded and returns early when it can; a panic is logged once.
//!
//! Each wait for a task's end polls for up to a minute of the test's own
//! counted time (`timing`): a stop of the test run (a timing check's
//! freeze) counts little of it (F-996).

mod timing;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::inbox::{Inbox, Never};
use kui_core::phase::{Config, Untracked};
use kui_tokio::{Cancelled, Scope, Sender};
use tokio::runtime::{Builder, Handle, Runtime};

fn workers() -> Runtime {
    Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime")
}

/// A current-thread runtime on a paused clock: time moves only when every
/// task waits on a timer.
fn paused() -> Runtime {
    Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("a paused runtime")
}

/// Reports its drop: a task's locals drop when the task ends.
struct Canary(mpsc::Sender<()>);

impl Drop for Canary {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

fn canary() -> (Canary, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    (Canary(tx), rx)
}

/// On a current-thread runtime: let the runtime run its tasks until the
/// canary has dropped.
async fn ended(dropped: mpsc::Receiver<()>) {
    for _ in 0..100 {
        if dropped.try_recv().is_ok() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the task lived on");
}

/// `elapsed` is `secs` on the paused clock (its timers round up to the
/// millisecond).
#[track_caller]
fn about(elapsed: Duration, secs: u64) {
    let want = Duration::from_secs(secs);
    assert!(
        elapsed >= want && elapsed < want + Duration::from_millis(5),
        "{elapsed:?}, not {want:?}"
    );
}

/// A task that never ends on its own: it ignores the soft cancel.
async fn stuck(canary: Canary) {
    let _canary = canary;
    std::future::pending::<()>().await;
}

kui_core::state! {
    /// A state that owns a scope, as a view's would.
    struct Tasks {
        seen: Local<u32>,
        scope: Untracked<Scope>,
    }
}

/// B5: removing the state that owns a scope ends its task, parked on a
/// full inbox in `ready()`: the inbox closes first (it gets `Closed`, with
/// a grace to see it), and the task ends well inside the grace (in counted
/// time), its canary dropped. With no grace the task is ended at once.
#[test]
fn removing_the_state_ends_a_task_parked_in_ready() {
    for grace in [Duration::ZERO, Duration::from_secs(5)] {
        let runtime = workers();
        let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
        let (inbox, tx) = Inbox::new(harness.core().changes(), 1, Never);
        let mut sender = Sender::new(tx);
        sender.try_send(1_u32).expect("the inbox has room for one");
        let (canary, dropped) = canary();
        let (saw, seen) = mpsc::channel();
        let (parked, parking) = mpsc::channel();
        let st = harness.edit(|lease| {
            let mut scope = Scope::new(runtime.handle()).with_grace(grace);
            scope
                .spawn(move |_| async move {
                    let _canary = canary;
                    let _ = parked.send(());
                    let _ = saw.send(sender.ready().await.is_err());
                })
                .expect("an open scope");
            let st = lease.insert_state(|cx| Tasks {
                seen: cx.local(0),
                scope: Untracked::new(scope),
            });
            lease.own_inbox(inbox, st, |tasks: &mut Tasks, marks, event: &mut u32| {
                tasks.seen.set(marks, *event);
            });
            st
        });
        timing::recv(&parking).expect("the task started");
        std::thread::sleep(Duration::from_millis(20));
        harness.edit(|lease| assert!(lease.remove_state(st)));
        let (ended, took) = timing::recv_took(&dropped);
        ended.expect("the task's canary dropped");
        if !grace.is_zero() {
            assert!(
                took < grace,
                "the task ended at the grace's end ({took:?} counted), not on Closed"
            );
            assert_eq!(timing::recv(&seen), Ok(true), "the parked send saw Closed");
        }
    }
}

/// A window's close (the `Harness`'s drop) drops its states, and with them
/// every task their scopes run.
#[test]
fn a_window_close_ends_every_task() {
    let runtime = workers();
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let (canaries, dropped): (Vec<_>, Vec<_>) = (0..3).map(|_| canary()).unzip();
    harness.edit(|lease| {
        let mut scope = Scope::new(runtime.handle());
        let mut child = scope.child();
        let mut canaries = canaries.into_iter();
        for canary in canaries.by_ref().take(2) {
            scope.spawn(|_| stuck(canary)).expect("an open scope");
        }
        child
            .spawn(|_| stuck(canaries.next().expect("three canaries")))
            .expect("an open scope");
        let _ = lease.insert_state(|cx| Tasks {
            seen: cx.local(0),
            scope: Untracked::new(scope),
        });
        // The child in a state of its own: the close ends it either way.
        let _ = lease.insert_state(|cx| Tasks {
            seen: cx.local(0),
            scope: Untracked::new(child),
        });
    });
    drop(harness);
    for (i, dropped) in dropped.iter().enumerate() {
        timing::recv(dropped).unwrap_or_else(|_| panic!("canary {i} lived on"));
    }
}

/// A parent's cancel ends its child's tasks, though the child's `Scope`
/// value lives on, and the parent counts the child's task while it runs.
#[test]
fn a_parents_cancel_ends_its_childrens_tasks() {
    let runtime = workers();
    let mut parent = Scope::new(runtime.handle());
    let mut child = parent.child();
    let (canary, dropped) = canary();
    child.spawn(|_| stuck(canary)).expect("an open scope");
    assert_eq!((parent.live(), child.live()), (1, 1));
    parent.cancel();
    timing::recv(&dropped).expect("the child's task ended");
    assert_eq!(
        child.spawn(|_| async {}),
        Err(Cancelled),
        "the child is cancelled too"
    );
    wait_until(|| parent.live() == 0 && child.live() == 0);
}

fn wait_until(done: impl Fn() -> bool) {
    assert!(timing::until(done), "timed out");
}

/// A grace (paused clock): the drop cancels the soft token, the task sends
/// its goodbye, and the task is ended at the grace, not before and not at
/// its own one-minute timer.
#[test]
fn a_grace_lets_a_task_say_goodbye_then_ends_it() {
    let runtime = paused();
    runtime.block_on(async {
        let start = tokio::time::Instant::now();
        let mut scope = Scope::new(&Handle::current()).with_grace(Duration::from_secs(5));
        let (goodbye, said) = tokio::sync::oneshot::channel();
        let (ended, end) = tokio::sync::oneshot::channel::<()>();
        scope
            .spawn(move |cancel| async move {
                let _ended = ended;
                cancel.cancelled().await;
                let _ = goodbye.send(tokio::time::Instant::now());
                tokio::time::sleep(Duration::from_mins(1)).await;
                unreachable!("the grace ends the task first");
            })
            .expect("an open scope");
        tokio::task::yield_now().await;
        drop(scope);
        let said = said.await.expect("the goodbye was sent");
        about(said - start, 0);
        let _ = end.await;
        about(start.elapsed(), 5);
    });
}

/// `close(within)` with a stuck task returns after `within`, the task
/// ended; a quick close returns at once.
#[test]
fn a_close_is_bounded_and_returns_early_when_it_can() {
    let runtime = paused();
    runtime.block_on(async {
        let start = tokio::time::Instant::now();
        let mut scope = Scope::new(&Handle::current());
        let (canary, dropped) = canary();
        scope.spawn(|_| stuck(canary)).expect("an open scope");
        scope.close(Duration::from_secs(2)).await;
        about(start.elapsed(), 2);
        ended(dropped).await;

        let start = tokio::time::Instant::now();
        let mut scope = Scope::new(&Handle::current());
        scope
            .spawn(|cancel| async move { cancel.cancelled().await })
            .expect("an open scope");
        scope.close(Duration::from_secs(10)).await;
        about(start.elapsed(), 0);
    });
}

/// A close dropped before its first poll still ends the subtree: its hard
/// cancel is the close's own drop guard.
#[test]
fn a_close_dropped_unpolled_still_ends_the_subtree() {
    let runtime = workers();
    let mut scope = Scope::new(runtime.handle());
    let (canary, dropped) = canary();
    scope.spawn(|_| stuck(canary)).expect("an open scope");
    drop(scope.close(Duration::from_mins(1)));
    timing::recv(&dropped).expect("the stuck task ended");
}

/// A parent's close counts a live child's stuck task: it waits `within`,
/// then ends it.
#[test]
fn a_parents_close_covers_a_live_childs_task() {
    let runtime = paused();
    runtime.block_on(async {
        let start = tokio::time::Instant::now();
        let parent = Scope::new(&Handle::current());
        let mut child = parent.child();
        let (canary, dropped) = canary();
        child.spawn(|_| stuck(canary)).expect("an open scope");
        parent.close(Duration::from_secs(3)).await;
        about(start.elapsed(), 3);
        ended(dropped).await;
        assert_eq!(child.live(), 0);
    });
}

/// A child dropped before the parent's close, a closed window's, still has
/// its grace: the close waits for the task it runs, which ends by itself.
/// This is what saves a write as the app quits.
#[test]
fn a_parents_close_waits_for_a_dropped_childs_grace() {
    let runtime = paused();
    runtime.block_on(async {
        let start = tokio::time::Instant::now();
        let root = Scope::new(&Handle::current());
        let mut window = root.child().with_grace(Duration::from_secs(10));
        let wrote = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&wrote);
        window
            .spawn(|_| async move {
                tokio::time::sleep(Duration::from_secs(2)).await;
                done.store(true, Ordering::SeqCst);
            })
            .expect("an open scope");
        tokio::task::yield_now().await;
        drop(window);
        root.close(Duration::from_secs(10)).await;
        about(start.elapsed(), 2);
        assert!(wrote.load(Ordering::SeqCst), "the write went out");
    });
}

/// `cancel` is permanent: a later spawn is refused and its closure dropped
/// unrun, here and in a child made before the cancel.
#[test]
fn a_cancelled_scope_refuses_new_tasks() {
    let runtime = workers();
    let mut scope = Scope::new(runtime.handle());
    let mut child = scope.child();
    scope.cancel();
    for scope in [&mut scope, &mut child] {
        let ran = Arc::new(AtomicBool::new(false));
        let (canary, dropped) = canary();
        let flag = Arc::clone(&ran);
        let refused = scope.spawn(move |_| {
            flag.store(true, Ordering::SeqCst);
            stuck(canary)
        });
        assert_eq!(refused, Err(Cancelled));
        assert!(!ran.load(Ordering::SeqCst), "the closure ran");
        assert_eq!(dropped.try_recv(), Ok(()), "the closure's captures dropped");
    }
}

/// A grace with nothing live spawns no reaper; the control, with one task
/// live, spawns one.
#[test]
fn a_grace_with_nothing_live_spawns_no_reaper() {
    let runtime = paused();
    runtime.block_on(async {
        let metrics = Handle::current().metrics();
        let idle = Scope::new(&Handle::current()).with_grace(Duration::from_secs(5));
        drop(idle);
        assert_eq!(
            metrics.num_alive_tasks(),
            0,
            "an idle scope's drop spawned a task"
        );

        let mut busy = Scope::new(&Handle::current()).with_grace(Duration::from_secs(5));
        let (canary, _dropped) = canary();
        busy.spawn(|_| stuck(canary)).expect("an open scope");
        assert_eq!(metrics.num_alive_tasks(), 1);
        drop(busy);
        assert_eq!(
            metrics.num_alive_tasks(),
            2,
            "control: the task and its reaper"
        );
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(metrics.num_alive_tasks(), 0, "both ended at the grace");
    });
}

/// Six scopes deep, past the four ancestors a task holds inline: every
/// ancestor counts the task, and the root's cancel ends it.
#[test]
fn a_deep_task_counts_in_every_ancestor() {
    let runtime = workers();
    let mut chain = vec![Scope::new(runtime.handle())];
    for _ in 0..5 {
        let child = chain.last().expect("a root").child();
        chain.push(child);
    }
    let (canary, dropped) = canary();
    chain
        .last_mut()
        .expect("six scopes")
        .spawn(|_| stuck(canary))
        .expect("an open scope");
    assert!(chain.iter().all(|scope| scope.live() == 1), "{chain:?}");
    chain[0].cancel();
    timing::recv(&dropped).expect("the deep task ended");
    wait_until(|| chain.iter().all(|scope| scope.live() == 0));
}

/// Counts the error events the `kui_tokio` target logs, on any thread.
struct Errors(AtomicUsize);

impl tracing::Subscriber for Errors {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "kui_tokio"
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::ERROR {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

fn errors() -> &'static Errors {
    static ERRORS: OnceLock<&'static Errors> = OnceLock::new();
    ERRORS.get_or_init(|| {
        let errors: &'static Errors = Box::leak(Box::new(Errors(AtomicUsize::new(0))));
        tracing::subscriber::set_global_default(Forward(errors)).expect("the test's subscriber");
        errors
    })
}

/// The global subscriber, forwarding to the leaked counter.
struct Forward(&'static Errors);

impl tracing::Subscriber for Forward {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        self.0.enabled(metadata)
    }

    fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        self.0.new_span(attributes)
    }

    fn record(&self, span: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        self.0.record(span, values);
    }

    fn record_follows_from(&self, span: &tracing::span::Id, follows: &tracing::span::Id) {
        self.0.record_follows_from(span, follows);
    }

    fn event(&self, event: &tracing::Event<'_>) {
        self.0.event(event);
    }

    fn enter(&self, span: &tracing::span::Id) {
        self.0.enter(span);
    }

    fn exit(&self, span: &tracing::span::Id) {
        self.0.exit(span);
    }
}

/// A task's panic is logged once, on the worker, and its scope's other
/// tasks run on (under unwind; the release profile aborts). The control: a
/// task ended by its scope's cancel logs nothing.
#[test]
fn a_panic_is_logged_once_and_the_siblings_run_on() {
    let errors = errors();
    let runtime = workers();
    let mut scope = Scope::new(runtime.handle());
    let (tick, ticks) = mpsc::channel();
    let (go, gone) = tokio::sync::oneshot::channel::<()>();
    scope
        .spawn(move |_| async move {
            let _ = gone.await;
            let _ = tick.send(());
        })
        .expect("an open scope");
    let before = errors.0.load(Ordering::SeqCst);
    let (planted, planted_dropped) = canary();
    scope
        .spawn(move |_| async move {
            let _planted = planted;
            tokio::task::yield_now().await;
            panic!("planted");
        })
        .expect("an open scope");
    timing::recv(&planted_dropped).expect("the panicked task ended");
    wait_until(|| scope.live() == 1);
    assert_eq!(errors.0.load(Ordering::SeqCst) - before, 1, "logged once");
    go.send(()).expect("the sibling waits");
    timing::recv(&ticks).expect("the sibling ran on");
    let (canary, dropped) = canary();
    scope.spawn(|_| stuck(canary)).expect("an open scope");
    scope.cancel();
    timing::recv(&dropped).expect("the cancelled task ended");
    assert_eq!(
        errors.0.load(Ordering::SeqCst) - before,
        1,
        "a cancel logs nothing"
    );
    // The second control: a task dropped while its thread unwinds for
    // another reason (a caller that fails with the runtime in hand) logs
    // nothing. In this test, not its own: the counter is global.
    let before = errors.0.load(Ordering::SeqCst);
    let unrelated = std::panic::catch_unwind(|| {
        let runtime = Builder::new_current_thread().build().expect("a runtime");
        let mut scope = Scope::new(runtime.handle());
        let (lingering, _dropped) = crate::canary();
        scope.spawn(|_| stuck(lingering)).expect("an open scope");
        runtime.block_on(tokio::task::yield_now());
        panic!("the caller fails");
    });
    assert!(unrelated.is_err());
    assert_eq!(
        errors.0.load(Ordering::SeqCst) - before,
        0,
        "an unrelated unwind logged a task panic"
    );
}

/// Each poll looks at the hard token before the task's future: a task
/// woken just as its scope ends is ended at that poll, its code not run
/// again (tokio-util's `run_until_cancelled` polls the future first, and
/// the task would run on once).
#[test]
fn a_task_woken_as_its_scope_ends_does_not_run_again() {
    let runtime = Builder::new_current_thread().build().expect("a runtime");
    let mut scope = Scope::new(runtime.handle());
    let notify = Arc::new(tokio::sync::Notify::new());
    let started = Arc::new(AtomicBool::new(false));
    let ran = Arc::new(AtomicBool::new(false));
    let (canary, dropped) = canary();
    {
        let (notify, started, ran) = (Arc::clone(&notify), Arc::clone(&started), Arc::clone(&ran));
        scope
            .spawn(move |_| async move {
                let _canary = canary;
                started.store(true, Ordering::SeqCst);
                notify.notified().await;
                ran.store(true, Ordering::SeqCst);
            })
            .expect("an open scope");
    }
    runtime.block_on(async {
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
    });
    assert!(started.load(Ordering::SeqCst), "the task parked first");
    notify.notify_one();
    scope.cancel();
    runtime.block_on(ended(dropped));
    assert!(
        !ran.load(Ordering::SeqCst),
        "the task ran after its scope's hard cancel"
    );
}
