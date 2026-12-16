//! Time a test can bound on a loaded or stopped machine.
//!
//! While a timing check or a window run holds the machine, its fence stops
//! other test runs (SIGSTOP) for minutes, then resumes them: a bound read
//! on the wall clock has run out by then, though nothing went wrong.
//! [`Running`] counts only what its own polls see, at most [`POLL_MOST`] a
//! poll, so a stop counts little of it; [`counted`] times one blocking call
//! that way. Both give upper bounds: a starved poller counts less, never
//! more. A lower bound is read on the wall clock, which a stop only
//! lengthens.
//!
//! A test whose purpose is a wall-clock bound asserts it only under
//! [`strict`]: the merge train's timing check runs the tests on its strict
//! list with `KUI_TIMING_STRICT=1`, on a quiet machine, with nothing
//! stopped. Every other run asserts the test's
//! orderings and a loose bound in counted time.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Whether this run asserts wall-clock bounds: `KUI_TIMING_STRICT=1`,
/// which only the timing check's quiet run sets.
pub(crate) fn strict() -> bool {
    std::env::var_os("KUI_TIMING_STRICT").is_some_and(|value| value == "1")
}

/// The most one poll of [`Running`] counts.
pub(crate) const POLL_MOST: Duration = Duration::from_secs(1);

/// The longest a test waits for a step that only a hang never takes, in
/// [`Running`] time: a stopped run counts little of it.
pub(crate) const NO_HURRY: Duration = Duration::from_mins(1);

/// How long one slice of [`recv`] waits on the wall clock before it polls.
const SLICE: Duration = Duration::from_millis(10);

/// The time a process ran, read from its own polls: each adds what passed
/// since the last, but at most [`POLL_MOST`]. A process stopped for a
/// while, or starved on a loaded machine, counts little of it, so a bound
/// read on it holds there, while a call that hangs still runs it out.
pub(crate) struct Running {
    last: Instant,
    ran: Duration,
}

impl Running {
    pub(crate) fn new() -> Self {
        Self {
            last: Instant::now(),
            ran: Duration::ZERO,
        }
    }

    /// The time run so far, this poll's share added.
    pub(crate) fn poll(&mut self) -> Duration {
        let now = Instant::now();
        self.ran += now.duration_since(self.last).min(POLL_MOST);
        self.last = now;
        self.ran
    }
}

/// `call`'s result, and the time it took in [`Running`] time, read by a
/// thread that polls every 5 ms while it runs.
pub(crate) fn counted<T>(call: impl FnOnce() -> T) -> (T, Duration) {
    let done = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&done);
    let poller = thread::spawn(move || {
        let mut running = Running::new();
        while !seen.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(5));
            running.poll();
        }
        running.poll()
    });
    let out = call();
    done.store(true, Ordering::Release);
    (out, poller.join().expect("the poller ends"))
}

/// `rx.recv_timeout(most)`, with `most` read in [`Running`] time: the wait
/// is made in short slices, each polled, so a run stopped for minutes while
/// it waits counts at most [`POLL_MOST`] of the stop, and a message that
/// never comes still runs it out.
pub(crate) fn recv<T>(rx: &mpsc::Receiver<T>, most: Duration) -> Result<T, mpsc::RecvTimeoutError> {
    let mut running = Running::new();
    loop {
        match rx.recv_timeout(SLICE) {
            Err(mpsc::RecvTimeoutError::Timeout) if running.poll() < most => {}
            got => return got,
        }
    }
}
