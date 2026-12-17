//! The loom model of a store's change mark (`src/mark.rs`), on its real
//! atomics: the source is included by path, and `src/sync.rs` gives it
//! loom's types under `cfg(all(test, loom))`.
//!
//! The save thread follows `saver::run` with one store: a pass, under the
//! store's io lock, saves the store when it is unsaved and not refused (the
//! save's step under the value lock, then `settle`), then reads the mark
//! again. It runs again at once for an unsaved store (the timed park,
//! modelled as a yield), and parks with no timeout when the store is saved
//! or its save was refused until a change. The writers are a `touch` with
//! no lock, as kui-app's capture calls it, and a `set` under the value
//! lock. A change wakes the thread only when it opens a burst. Nothing
//! unparks the thread at the end: a lost wake leaves it parked for good,
//! which loom reports as a deadlock.
//!
//! The process's count of unsaved stores (`DIRTY_STORES`) is modelled too:
//! whenever a thread reads the store unsaved, the count is at least one (a
//! flush of every store reads 0 as "nothing to do"). The save thread reads
//! it at each pass; in the plain arm the writers also read it after their
//! changes, from outside the save, as `flush_all` on another thread does
//! (only there: those reads are most of the run's interleavings, and the
//! arms with a refused save or a retire keep the save thread's read and the
//! count at the end). The count ends at 0, also when the store is retired
//! (`Shared::finish`, under the io lock) with a change unsaved. A change
//! from saved always wakes the thread.
//!
//! The thread's park is modelled as std's is, a token under a mutex and a
//! condvar (an unpark before the park is kept): loom's own `park` would let
//! an unpark wake a thread blocked on the value lock.
//!
//! Run with
//! `LOOM_MAX_PREEMPTIONS=2 RUSTFLAGS="--cfg loom" cargo test --release -p
//! kui-persist --test loom_mark` (the floor's `loom-persist` step).

#![cfg(loom)]

#[allow(dead_code)]
#[path = "../src/sync.rs"]
mod sync;

#[allow(dead_code)]
#[path = "../src/mark.rs"]
mod mark;

use loom::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use loom::sync::{Arc, Condvar, Mutex};
use loom::thread;

use mark::Mark;

/// The store's parts the protocol touches: its mark, the value lock a
/// `set` and the save's step take (a `touch` takes none), the io lock a
/// save pass and a retire take, whether it is retired; the process's count
/// of unsaved stores; and the save thread's park.
struct Store {
    mark: Mark,
    value: Mutex<()>,
    io: Mutex<()>,
    closed: AtomicBool,
    unsaved: AtomicUsize,
    park: Park,
}

/// std's park and unpark: one token, kept by an unpark that comes first.
struct Park {
    token: Mutex<bool>,
    woken: Condvar,
}

impl Park {
    fn park(&self) {
        let mut token = self.token.lock().expect("not poisoned");
        while !*token {
            token = self.woken.wait(token).expect("not poisoned");
        }
        *token = false;
    }

    fn unpark(&self) {
        *self.token.lock().expect("not poisoned") = true;
        self.woken.notify_one();
    }
}

/// The changes the model makes: two touches and one set.
const CHANGES: u64 = 3;

#[derive(Clone, Copy)]
enum Arm {
    Plain,
    /// The first save is refused for good (a torn value) when more changes
    /// are still to come, so the thread waits, parked with no timeout, for
    /// the change that lifts it.
    Refused,
    /// The store is retired once every change is made, as its last handle
    /// drops (the close's unpark included), whatever the save got to.
    Retired,
}

/// One change; `true` when it opened a burst (the caller wakes the thread).
fn change(store: &Store) -> bool {
    let change = store.mark.change(&store.unsaved);
    assert!(
        !change.was_clean || change.opened,
        "a change from saved woke nothing"
    );
    change.opened
}

/// A read of the count by a thread outside the save, as `flush_all`'s.
/// The mark read twice the same: no change and no settle came between, so
/// the store was unsaved all the while and must be counted: once, or more
/// for an instant (a change from saved that lost its race, a settle yet to
/// take its one off), never more than one per thread, and never wrapped.
fn observe(store: &Store) {
    let before = store.mark.load();
    let counted = store.unsaved.load(Ordering::Acquire);
    if mark::dirty(before) && store.mark.load() == before {
        assert!(
            (1..=3).contains(&counted),
            "an unsaved store is not counted ({counted}), read from outside the save"
        );
    }
}

fn save_thread(store: &Store, arm: Arm) {
    let mut refuse = matches!(arm, Arm::Refused);
    let mut blocked: Option<u64> = None;
    loop {
        let bits = {
            let _io = store.io.lock().expect("not poisoned");
            if store.closed.load(Ordering::Acquire) {
                return;
            }
            let bits = store.mark.load();
            if mark::dirty(bits) {
                assert!(
                    store.unsaved.load(Ordering::Acquire) >= 1,
                    "an unsaved store is not counted"
                );
            }
            if mark::dirty(bits) && blocked != Some(mark::count(bits)) {
                let begun = {
                    let _held = store.value.lock().expect("not poisoned");
                    store.mark.begin_save()
                };
                if let Some(count) = begun {
                    if refuse && count < CHANGES {
                        refuse = false;
                        blocked = Some(count);
                    } else {
                        store.mark.settle(count, &store.unsaved);
                    }
                }
            }
            // The next wake, from the mark as it stands after the pass.
            store.mark.load()
        };
        if store.closed.load(Ordering::Acquire) {
            return;
        }
        if !mark::dirty(bits) {
            if mark::count(bits) == CHANGES && !matches!(arm, Arm::Retired) {
                return;
            }
            store.park.park();
        } else if blocked == Some(mark::count(bits)) {
            store.park.park();
        } else {
            thread::yield_now();
        }
    }
}

fn model(arm: Arm) {
    loom::model(move || {
        let store = Arc::new(Store {
            mark: Mark::new(),
            value: Mutex::new(()),
            io: Mutex::new(()),
            closed: AtomicBool::new(false),
            unsaved: AtomicUsize::new(0),
            park: Park {
                token: Mutex::new(false),
                woken: Condvar::new(),
            },
        });
        let saver = {
            let store = Arc::clone(&store);
            thread::spawn(move || save_thread(&store, arm))
        };
        let toucher = {
            let store = Arc::clone(&store);
            thread::spawn(move || {
                for touch in 1..=2 {
                    if change(&store) {
                        store.park.unpark();
                    }
                    if touch == 1 && matches!(arm, Arm::Plain) {
                        observe(&store);
                    }
                }
            })
        };
        // The set, on this thread, under the value lock.
        let opened = {
            let _held = store.value.lock().expect("not poisoned");
            change(&store)
        };
        if opened {
            store.park.unpark();
        }
        if matches!(arm, Arm::Plain) {
            observe(&store);
        }
        toucher.join().expect("the toucher");
        if matches!(arm, Arm::Retired) {
            {
                let _io = store.io.lock().expect("not poisoned");
                store.closed.store(true, Ordering::Release);
                store.mark.retire(&store.unsaved);
            }
            store.park.unpark();
        }
        saver.join().expect("the save thread");
        let bits = store.mark.load();
        assert!(!mark::dirty(bits));
        assert_eq!(store.unsaved.load(Ordering::Acquire), 0, "the count");
        if !matches!(arm, Arm::Retired) {
            assert_eq!(mark::count(bits), CHANGES);
        }
    });
}

/// Every change is saved: none is lost between a save's step and its
/// settle, whichever writer made it, with or without the value lock.
#[test]
fn every_change_is_saved_or_wakes_the_thread() {
    model(Arm::Plain);
}

/// A save refused until a change leaves the store unsaved with the thread
/// parked for good; the next change, though the store is already unsaved,
/// still wakes it.
#[test]
fn a_change_after_a_refused_save_wakes_the_thread() {
    model(Arm::Refused);
}

/// A store retired with a change unsaved, or after its last save settled,
/// leaves the count of unsaved stores at 0: one decrement per store.
#[test]
fn a_retired_store_leaves_the_count_at_zero() {
    model(Arm::Retired);
}

/// A change on a store another thread's change just made unsaved adds
/// nothing to the count of unsaved stores, yet reads it at least one right
/// after, with no read of the mark between: what kui-app's capture does
/// (`touch`, then `save_all_soon`, which reads only the count). Only the
/// Acquire half of the change's exchange orders that read after the other
/// change's increment; the models above all read the mark first.
///
/// Both changes run on threads of their own, the model's thread only
/// joining them: loom (0.7) never runs a thread it has just spawned ahead
/// of the spawner's next atomic step, so a change made on the spawning
/// thread always takes its guess before the other change, and never sees
/// its mark without the increment's synchronization (its own increment
/// and exchange read the latest values). With both spawned, either change
/// can run whole first, and the other's relaxed guess can read its mark.
#[test]
fn a_change_on_an_unsaved_store_reads_the_count() {
    loom::model(|| {
        let mark = Arc::new(Mark::new());
        let unsaved = Arc::new(AtomicUsize::new(0));
        let change = |reads: bool| {
            let mark = Arc::clone(&mark);
            let unsaved = Arc::clone(&unsaved);
            thread::spawn(move || {
                mark.change(&unsaved);
                if reads {
                    assert!(
                        unsaved.load(Ordering::Acquire) >= 1,
                        "a change read the count of unsaved stores as 0"
                    );
                }
            })
        };
        let first = change(false);
        let second = change(true);
        first.join().expect("the first change");
        second.join().expect("the second change");
    });
}
