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

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// The most one poll of [`Running`] counts.
pub(crate) const POLL_MOST: Duration = Duration::from_secs(1);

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
