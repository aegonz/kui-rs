//! The loom model of the worker's wake (`src/link.rs`), on its real
//! atomics: the source is included by path, and `src/sync.rs` gives it
//! loom's types under `cfg(all(test, loom))`.
//!
//! The worker's side follows `Pump::settle` and the thread's loop: it does
//! what is due at the `applied` it reads, and when it waits on an apply it
//! asks for a wake (`Link::arm`) and parks in a model of the row table's
//! wait (a sticky nudge: a flag under a mutex and a condvar). The UI's side
//! is `Link::applied_now`. A lost wake leaves the worker parked for good,
//! which loom reports as a deadlock.
//!
//! Run with
//! `LOOM_MAX_PREEMPTIONS=3 RUSTFLAGS="--cfg loom" cargo test --release -p
//! kui-data --test loom_link` (the floor's `loom-data` step).

#![cfg(loom)]

#[allow(dead_code)]
#[path = "../src/sync.rs"]
mod sync;

#[allow(dead_code)]
#[path = "../src/link.rs"]
mod link;

use loom::sync::atomic::{AtomicU64, Ordering};
use loom::sync::{Arc, Condvar, Mutex};
use loom::thread;

use link::{Link, Nudge};

/// The row table's wait, modelled: a nudge is sticky.
#[derive(Default)]
struct Park {
    nudged: Mutex<bool>,
    woken: Condvar,
}

impl Park {
    /// Block until nudged (at once if nudged before), then take the nudge.
    fn wait(&self) {
        let mut nudged = self.nudged.lock().expect("not poisoned");
        while !*nudged {
            nudged = self.woken.wait(nudged).expect("not poisoned");
        }
        *nudged = false;
    }
}

struct Wake(Arc<Park>);

impl Nudge for Wake {
    fn nudge(&self) {
        *self.0.nudged.lock().expect("not poisoned") = true;
        self.0.woken.notify_one();
    }
}

/// What the worker waits on the apply for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Behind {
    /// Changes behind the publication in flight: the gated push.
    Changes,
    /// Keys the publication in flight released: the frees.
    Frees,
    /// Nothing: it parks without asking for a wake.
    Nothing,
}

/// The worker pushed publication 1 and has `behind` behind it; the UI
/// applies 1, from another thread, at any point (also while the worker is
/// still busy before it settles). The worker ends having done what the
/// apply made due; with nothing behind, the apply sends no nudge.
fn model(behind: Behind) {
    loom::model(move || {
        let park = Arc::new(Park::default());
        let link = Arc::new(Link::new(Box::new(Wake(Arc::clone(&park)))));
        // Work the worker does after the apply made it due.
        let done = Arc::new(AtomicU64::new(0));
        let ui = {
            let link = Arc::clone(&link);
            thread::spawn(move || link.applied_now(1))
        };
        let last_pushed = 1;
        // Busy: the work of the turn that pushed, a point the apply may
        // land before or after.
        thread::yield_now();
        if behind != Behind::Nothing {
            loop {
                // Settle: do what is due at the `applied` read now.
                let applied = link.applied();
                if applied == last_pushed {
                    // The push behind the gate, or the frees.
                    done.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                // It waits on the apply: ask for a wake, then look again.
                if link.arm(applied) {
                    continue;
                }
                park.wait();
            }
        }
        ui.join().expect("the UI thread");
        if behind == Behind::Nothing {
            assert_eq!(
                link.nudges(),
                0,
                "an apply with nothing behind nudges nothing"
            );
        } else {
            assert_eq!(done.load(Ordering::Relaxed), 1);
        }
    });
}

/// Two publications, one after the other: the first with changes behind
/// it, which the worker waits out; the second with nothing. A flag left set
/// by the first wait would make the second apply nudge.
fn model_two() {
    loom::model(|| {
        let park = Arc::new(Park::default());
        let link = Arc::new(Link::new(Box::new(Wake(Arc::clone(&park)))));
        let apply = |seq| {
            let link = Arc::clone(&link);
            thread::spawn(move || link.applied_now(seq))
        };
        let ui = apply(1);
        loop {
            let applied = link.applied();
            if applied == 1 {
                break;
            }
            if !link.arm(applied) {
                park.wait();
            }
        }
        ui.join().expect("the UI thread");
        let nudges = link.nudges();
        apply(2).join().expect("the UI thread");
        assert_eq!(link.applied(), 2);
        assert_eq!(link.nudges(), nudges, "the flag was left set");
    });
}

/// A publication in flight with changes behind it: the apply always ends
/// in the gated push.
#[test]
fn link_never_loses_a_wake() {
    model(Behind::Changes);
    model(Behind::Frees);
    model(Behind::Nothing);
    model_two();
}
