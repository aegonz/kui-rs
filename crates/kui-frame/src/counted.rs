//! Counted time for tests that wait: each gap between two polls counts up
//! to [`GAP`] and no further.
//!
//! The quiet fence stops a test process (SIGSTOP) for minutes, and a loaded
//! machine starves a thread for seconds; a bound on wall time then fails a
//! test whose waited-for thing came. A bound on counted time fails only when
//! it did not come, and only a failing run waits the bound out. A gap still
//! counts its cap, so a poller starved on every poll still reaches its bound.
//! A call judged by its own time ([`while_running`]) reports its wall time
//! too: a try a long stop spoiled is made again ([`unspoiled`]).
//!
//! For tests only: behind the `testing` feature. No product build turns it
//! on, but kui-render-bench takes kui-host with `testing` as a normal
//! dependency, so the bench's own binaries (its benches and the timing
//! check) compile this module; nothing in them calls it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The most one gap between two polls counts. A longer gap is a stop or a
/// starved thread, not the time being waited for.
pub const GAP: Duration = Duration::from_millis(100);

/// How often [`until`] and [`while_running`] poll.
pub const POLL: Duration = Duration::from_millis(1);

/// Time counted across polls.
#[derive(Debug)]
pub struct Counted {
    last: Instant,
    total: Duration,
}

impl Counted {
    /// Nothing counted yet; the first gap runs from now.
    #[must_use]
    pub fn start() -> Self {
        Self {
            last: Instant::now(),
            total: Duration::ZERO,
        }
    }

    /// Count the gap since the last read, at most [`GAP`], and return the
    /// total.
    pub fn read(&mut self) -> Duration {
        self.read_at(Instant::now())
    }

    /// [`Self::read`] as if read at `now`.
    pub fn read_at(&mut self, now: Instant) -> Duration {
        self.total += now.saturating_duration_since(self.last).min(GAP);
        self.last = self.last.max(now);
        self.total
    }
}

/// Poll `done` every [`POLL`] until it returns true, or until `limit` of
/// counted time has passed; whether it returned true.
pub fn until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let mut counted = Counted::start();
    loop {
        if done() {
            return true;
        }
        if counted.read() >= limit {
            return false;
        }
        std::thread::sleep(POLL);
    }
}

/// A timed call's time: counted across polls, and on the wall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Took {
    /// Time counted across the watcher's polls: a stop counts at most
    /// [`GAP`].
    pub counted: Duration,
    /// Wall time, stops included.
    pub wall: Duration,
}

impl Took {
    /// Whether a stop spoiled a judgement against `limit`: the wall reached
    /// it while counted time did not, so a call that ran its whole length
    /// (a failing one) could hide in the stop. A spoiled try is made again
    /// ([`unspoiled`]); a try under `limit` on the wall needs no counting.
    pub fn spoiled(self, limit: Duration) -> bool {
        self.wall >= limit && self.counted < limit
    }
}

/// Run `f` while a watcher thread counts its time; its result and its
/// time. A stop of the process during `f` counts at most [`GAP`].
pub fn while_running<R>(f: impl FnOnce() -> R) -> (R, Took) {
    /// Ends the watcher as the call returns, or unwinds.
    struct Done(Arc<AtomicBool>);
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let begun = Instant::now();
    let done = Done(Arc::new(AtomicBool::new(false)));
    let watcher = {
        let done = Arc::clone(&done.0);
        std::thread::spawn(move || {
            let mut counted = Counted::start();
            while !done.load(Ordering::Acquire) {
                std::thread::sleep(POLL);
                counted.read();
            }
            counted.read()
        })
    };
    let result = f();
    drop(done);
    let counted = watcher.join().expect("the watcher thread");
    let wall = begun.elapsed();
    (result, Took { counted, wall })
}

/// How many tries [`unspoiled`] makes.
pub const TRIES: u32 = 5;

/// Make `attempt` until a try is not spoiled, at most [`TRIES`] times.
///
/// A try that returns `Some` ends it with its value; a spoiled one returns
/// `None` and is named on stderr. Panics when a stop spoiled every try: a
/// passing call returns in milliseconds, so that many stops of a minute or
/// more, each inside one, point at a failing call instead.
pub fn unspoiled<R>(mut attempt: impl FnMut() -> Option<R>) -> R {
    for tried in 1..=TRIES {
        if let Some(value) = attempt() {
            return value;
        }
        eprintln!("counted: a stop spoiled try {tried} of {TRIES}");
    }
    panic!("a stop spoiled all {TRIES} tries");
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Gaps up to [`GAP`] count in full; a longer one, a stop, counts the
    /// cap and nothing of the rest, however long.
    #[test]
    fn a_stop_longer_than_the_gap_counts_only_the_cap() {
        let mut counted = Counted::start();
        let from = counted.last;
        assert_eq!(counted.read_at(from + ms(40)), ms(40));
        assert_eq!(
            counted.read_at(from + ms(140)),
            ms(140),
            "a gap of the cap counts whole"
        );
        // A stop of five minutes, then polling resumes.
        let resumed = from + ms(140) + Duration::from_mins(5);
        assert_eq!(
            counted.read_at(resumed),
            ms(240),
            "the stop counted past the cap"
        );
        assert_eq!(counted.read_at(resumed + ms(30)), ms(270));
        // Just over the cap counts the cap.
        let over = resumed + ms(30) + GAP + ms(1);
        assert_eq!(counted.read_at(over), ms(370));
        // An instant before the last read counts nothing and moves nothing back.
        assert_eq!(counted.read_at(from), ms(370));
        assert_eq!(counted.read_at(over + ms(5)), ms(375));
    }

    /// `until` returns as soon as its condition holds, and gives up after
    /// its limit of counted time.
    #[test]
    fn until_returns_on_the_condition_or_after_its_limit() {
        let mut polls = 0;
        assert!(until(Duration::from_mins(1), || {
            polls += 1;
            polls == 3
        }));
        assert_eq!(polls, 3);
        assert!(!until(ms(20), || false));
    }

    /// `while_running` returns the call's result and counts no more than
    /// the call's wall time, which it reports too (a stop or a starved
    /// watcher only counts less).
    #[test]
    fn while_running_counts_no_more_than_the_call_took() {
        let begun = Instant::now();
        let (answer, took) = while_running(|| {
            std::thread::sleep(ms(30));
            42
        });
        let wall = begun.elapsed();
        assert_eq!(answer, 42);
        assert!(took.counted <= took.wall, "{took:?}");
        assert!(
            took.wall >= ms(30) && took.wall <= wall,
            "{took:?} of {wall:?}"
        );
    }

    /// `while_running` does count: a 50 ms sleep counts at least 20 ms in
    /// one of [`TRIES`] tries (a stop or a starved watcher can spoil a
    /// try, not all of them).
    #[test]
    fn while_running_counts_the_call() {
        let mut best = Duration::ZERO;
        for _ in 0..TRIES {
            let ((), took) = while_running(|| std::thread::sleep(ms(50)));
            best = best.max(took.counted);
            if best >= ms(20) {
                return;
            }
        }
        panic!("no try of a 50 ms sleep counted 20 ms: best {best:?}");
    }

    /// A try is spoiled only when the wall reached the limit and counted
    /// time did not; `unspoiled` makes the next try, and gives up after
    /// [`TRIES`].
    #[test]
    fn a_stop_spoils_a_try_and_unspoiled_makes_another() {
        let took = |counted, wall| Took {
            counted: ms(counted),
            wall: ms(wall),
        };
        assert!(!took(10, 10).spoiled(ms(50)), "under the limit");
        assert!(took(10, 60).spoiled(ms(50)), "a stop of 50 ms");
        assert!(
            !took(60, 60).spoiled(ms(50)),
            "ran out: judged, not spoiled"
        );
        let mut tries = 0;
        let value = unspoiled(|| {
            tries += 1;
            (tries == 3).then_some(tries)
        });
        assert_eq!((value, tries), (3, 3));
    }

    #[test]
    #[should_panic(expected = "a stop spoiled all 5 tries")]
    fn unspoiled_fails_when_every_try_was_spoiled() {
        unspoiled(|| None::<()>);
    }
}
