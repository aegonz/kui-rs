//! Orderings and time that a stopped or loaded machine cannot break
//! (F-996), for the tests that wait on a runtime, a task or a socket.
//!
//! While a timing check or a window run holds the machine, its fence stops
//! other test runs (SIGSTOP), threads and runtime workers together, for
//! minutes, then resumes them: a sleep that stood for "the server's turn has
//! ended" or a bound read on the wall clock has run out by then, though
//! nothing went wrong. [`settle`] waits for the turn itself; [`Running`] and
//! [`Ticker`] count only what their own polls see, at most [`POLL_MOST`] a
//! poll, so a stop counts little of it.
//!
//! A test whose purpose is a wall-clock bound asserts it only under
//! [`strict`]: the merge train's timing check runs the tests on its strict
//! list with `KUI_TIMING_STRICT=1`, on a quiet machine, with nothing
//! stopped. Every other run asserts the test's
//! outcomes and a loose bound in counted time.

#![allow(dead_code)] // each test binary uses a subset

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// The most one poll of [`Running`] or [`Ticker`] counts.
pub const POLL_MOST: Duration = Duration::from_millis(100);

/// How long, of a test's own running, it waits for what must come.
pub const MUST_COME: Duration = Duration::from_mins(1);

/// Whether this run asserts wall-clock bounds: `KUI_TIMING_STRICT=1`,
/// which only the timing check's quiet run sets.
pub fn strict() -> bool {
    std::env::var_os("KUI_TIMING_STRICT").is_some_and(|value| value == "1")
}

/// The time a test ran, read from its own polls: each adds what passed since
/// the last, but at most [`POLL_MOST`]. A test stopped for a while counts
/// little of it, while a wait that never ends still runs it out.
pub struct Running {
    last: Instant,
    ran: Duration,
}

impl Running {
    pub fn new() -> Self {
        Self {
            last: Instant::now(),
            ran: Duration::ZERO,
        }
    }

    /// The time run so far, this poll's share added.
    pub fn poll(&mut self) -> Duration {
        self.poll_at(Instant::now())
    }

    /// [`Running::poll`] at `now`.
    pub fn poll_at(&mut self, now: Instant) -> Duration {
        self.ran += now.saturating_duration_since(self.last).min(POLL_MOST);
        self.last = now;
        self.ran
    }
}

/// [`Running`] time read by a thread of its own, every 5 ms, so a test can
/// time a call that blocks: [`Ticker::now`] before and after it. Stops when
/// dropped.
pub struct Ticker {
    ran_ns: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Ticker {
    pub fn start() -> Self {
        let ran_ns = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (ran, stopped) = (Arc::clone(&ran_ns), Arc::clone(&stop));
        let thread = thread::spawn(move || {
            let mut running = Running::new();
            while !stopped.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(5));
                let now = u64::try_from(running.poll().as_nanos()).unwrap_or(u64::MAX);
                ran.store(now, Ordering::Release);
            }
        });
        Self {
            ran_ns,
            stop,
            thread: Some(thread),
        }
    }

    /// The counted time so far.
    pub fn now(&self) -> Duration {
        Duration::from_nanos(self.ran_ns.load(Ordering::Acquire))
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Waits until every worker of `runtime` has ended the poll it was in when
/// this was called: a task on each, held until all have started, so no
/// worker is still in a server's turn that began before. A test that saw a
/// handler run (its log) thus knows that turn's take and its flush are done:
/// the answer pushed, or refused by a full inbox and kept. The 20 ms sleeps
/// this replaces only made that likely. It does not wait for a task that is
/// only woken (queued, not yet polled).
///
/// Each task here blocks its worker until all have arrived, so no two land
/// on one worker and none is skipped. It holds when:
/// - the code under test runs on the runtime's workers only, as the
///   servers here do (a scope spawns its tasks on its handle), never under
///   `block_on`, `spawn_blocking` or `block_in_place`;
/// - it is called from a thread that is not a worker, with no worker held
///   by the test;
/// - the runtime is multi-thread: a current-thread runtime runs no task
///   unless its thread drives it, so it is refused.
pub fn settle(runtime: &tokio::runtime::Runtime) {
    assert_eq!(
        runtime.handle().runtime_flavor(),
        tokio::runtime::RuntimeFlavor::MultiThread,
        "settle waits for a multi-thread runtime's workers"
    );
    let workers = runtime.metrics().num_workers();
    let arrived = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    // Lets the tasks go at the end, or when anything here fails: a held
    // worker would hold the runtime's drop.
    let _go = Go(Arc::clone(&gate));
    for _ in 0..workers {
        let (arrived, gate) = (Arc::clone(&arrived), Arc::clone(&gate));
        runtime.spawn(async move {
            // Blocks its worker until all have arrived: no worker takes
            // another task meanwhile.
            arrived.fetch_add(1, Ordering::AcqRel);
            let (open, opened) = &*gate;
            let mut open = open.lock().unwrap_or_else(PoisonError::into_inner);
            while !*open {
                open = opened.wait(open).unwrap_or_else(PoisonError::into_inner);
            }
        });
    }
    let mut running = Running::new();
    while arrived.load(Ordering::Acquire) < workers {
        assert!(running.poll() < MUST_COME, "the runtime's workers settle");
        // An idle worker may take every task here into its own queue and
        // block on the first, leaving the rest for a parked worker that no
        // one wakes: each spawn wakes one, which then steals them.
        runtime.spawn(async {});
        thread::sleep(Duration::from_millis(1));
    }
}

/// Opens its gate when dropped.
struct Go(Arc<(Mutex<bool>, Condvar)>);

impl Drop for Go {
    fn drop(&mut self) {
        let (open, opened) = &*self.0;
        *open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        opened.notify_all();
    }
}

/// `rx`'s next message, waiting up to [`MUST_COME`] of [`Running`] time:
/// a stop of the machine while it waits counts little.
pub fn recv<T>(rx: &mpsc::Receiver<T>) -> Result<T, mpsc::RecvTimeoutError> {
    recv_took(rx).0
}

/// [`recv`], and the [`Running`] time it waited.
pub fn recv_took<T>(rx: &mpsc::Receiver<T>) -> (Result<T, mpsc::RecvTimeoutError>, Duration) {
    let mut running = Running::new();
    loop {
        match rx.recv_timeout(Duration::from_millis(5)) {
            Err(mpsc::RecvTimeoutError::Timeout) if running.poll() < MUST_COME => {}
            other => return (other, running.poll()),
        }
    }
}

/// Polls `done` every millisecond until it holds, for up to [`MUST_COME`]
/// of [`Running`] time; whether it held.
pub fn until(mut done: impl FnMut() -> bool) -> bool {
    let mut running = Running::new();
    while running.poll() < MUST_COME {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(1));
    }
    done()
}
