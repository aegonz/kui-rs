//! Time a test can bound on a loaded or stopped machine.
//!
//! While a timing check or a window run holds the machine, its fence stops
//! other test runs (SIGSTOP) for minutes, then resumes them: a bound read
//! on the wall clock has run out by then, though nothing went wrong.
//! [`Running`] counts only what its own polls see, at most [`POLL_MOST`] a
//! poll, so a stop counts little of it; [`until`] and [`recv`] wait that
//! way, and [`counted`] times one blocking call that way. Each is an upper
//! bound that a hang still runs out; a starved poller counts less, never
//! more. A lower bound is read on the wall clock, which a stop only
//! lengthens.
//!
//! A call that takes its own wall bound (a flush) gets [`WALL`] where the
//! test only waits for it, so a stop shorter than that does not fail it.
//!
//! A test whose purpose is a wall-clock bound asserts it only under
//! [`strict`]: the merge train's timing check runs the tests on its strict
//! list (`scripts/timing-strict.txt`) with `KUI_TIMING_STRICT=1`, on a
//! quiet machine, with nothing stopped. Every other run prints the reading
//! and asserts the test's orderings. Each such assert is marked
//! `quiet-only:`.
//!
//! The integration tests include this file by path.

#![allow(dead_code, reason = "each test binary uses a part of it")]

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

/// The wall bound given to a call the test only waits for (a flush that
/// must save): long enough that a run stopped for a while still finds it
/// running, short enough that a hang fails the test.
pub(crate) const WALL: Duration = Duration::from_mins(2);

/// The most [`Running`] time a call may take that must return at once
/// (with its answer, not after a wait for its bound): a quarter of
/// [`WALL`], so a call that waited out a `WALL` bound runs it out, while a
/// run stopped many times over still counts far less.
pub(crate) const AT_ONCE: Duration = Duration::from_secs(30);

/// How long one poll of [`until`] or one slice of [`recv`] waits.
const SLICE: Duration = Duration::from_millis(5);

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

/// Whether `done` comes true within `most` of [`Running`] time, polled
/// every few milliseconds (`done` may itself wait a little, as
/// `Gate::arrived` does).
pub(crate) fn until(most: Duration, mut done: impl FnMut() -> bool) -> bool {
    let mut running = Running::new();
    loop {
        if done() {
            return true;
        }
        if running.poll() >= most {
            return done();
        }
        thread::sleep(SLICE);
    }
}

/// `read`'s count once it stops moving: unchanged for 10 polls 10 ms
/// apart, at most 6,000 polls (a minute and more). Counted in polls, not on
/// the wall clock: a run stopped while it waits (the counted thread with
/// it) counts the stop as one poll, and the count still has nine to move
/// in. For the save thread's passes: a loaded machine runs a pass late,
/// and a fixed sleep would read it in the next step's count.
pub(crate) fn settled(mut read: impl FnMut() -> u64) -> u64 {
    let mut last = read();
    let mut unchanged = 0;
    for _ in 0..6_000 {
        thread::sleep(Duration::from_millis(10));
        let now = read();
        if now != last {
            (last, unchanged) = (now, 0);
        } else {
            unchanged += 1;
            if unchanged >= 10 {
                return now;
            }
        }
    }
    panic!("the count never settled");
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

/// `call`'s result, and the time it took in [`Running`] time, read by a
/// thread that polls every 5 ms while it runs.
pub(crate) fn counted<T>(call: impl FnOnce() -> T) -> (T, Duration) {
    let done = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&done);
    let poller = thread::spawn(move || {
        let mut running = Running::new();
        while !seen.load(Ordering::Acquire) {
            thread::sleep(SLICE);
            running.poll();
        }
        running.poll()
    });
    let out = call();
    done.store(true, Ordering::Release);
    (out, poller.join().expect("the poller ends"))
}

/// A wall-clock reading a quiet-only assert would bound: asserted under
/// [`strict`], printed otherwise (`what`: the reading's name).
pub(crate) fn quiet_only(what: &str, ok: bool, reading: impl std::fmt::Debug) {
    if strict() {
        assert!(ok, "{what}: {reading:?}");
    } else if !ok {
        eprintln!("quiet-only (not asserted, KUI_TIMING_STRICT unset): {what}: {reading:?}");
    } else {
        eprintln!("quiet-only reading: {what}: {reading:?}");
    }
}
