//! The save thread itself: in real time, when it saves, and its flush;
//! and its list of stores.

use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use super::time::{self, NO_HURRY, WALL};
use super::{Prefs, TempDir, envelope_of, eventually, manual, open, prefs, save, saved_size};
use crate::fs::Op;
use crate::saver::{Closed, Due, Job, Mode, Outcome, Tick, enlist};
use crate::shim::{Call, Recorder};
use crate::{Flushed, SaveError, Store, StoreOptions};

/// The times the store's file was replaced, from the recorder.
fn replaced(calls: &[Call]) -> Vec<Instant> {
    calls
        .iter()
        .filter(|call| call.op == Op::Rename && call.to.as_deref() == Some("prefs.json"))
        .map(|call| call.at)
        .collect()
}

/// Waits for the store's file to be replaced, at most [`NO_HURRY`] of
/// running time; the times seen (each the recorder's own, so the poll's
/// pace does not move them).
fn wait_for_save(recorder: &Recorder) -> Vec<Instant> {
    let mut seen = Vec::new();
    time::until(NO_HURRY, || {
        seen.extend(replaced(&recorder.take()));
        !seen.is_empty()
    });
    seen
}

/// With the default options: a lone change saves about 200 ms after it; a
/// change every 16 ms for 5 s saves about once a second; and the last
/// change is saved at most 1 s plus one write after it.
///
/// On the timing check's strict list: the upper bounds and the burst's
/// count are asserted only there ([`time::strict`]); every run asserts the
/// lone save's lower bound (a stop only lengthens it) and that the last
/// change reaches the file.
#[test]
fn quiet_and_ceiling() {
    let dir = TempDir::new("quiet");
    let (store, _) = Store::<Prefs>::open(dir.path(), StoreOptions::default()).expect("open");
    let recorder = Recorder::new(dir.path());

    let start = Instant::now();
    store.set(prefs("dark", 1));
    let saves = wait_for_save(&recorder);
    let after = saves
        .first()
        .expect("the lone change was never saved")
        .duration_since(start);
    assert!(
        after >= Duration::from_millis(195),
        "a lone change saved after {after:?}, before its quiet period"
    );
    // quiet-only: a lone change saves soon after its quiet period.
    time::quiet_only(
        "a lone change saved after (bound 1.5 s)",
        after < Duration::from_millis(1500),
        after,
    );

    let mut saves = Vec::new();
    let burst = Instant::now();
    let mut n = 1;
    while burst.elapsed() < Duration::from_secs(5) {
        n += 1;
        store.update(|p| p.font_size = n);
        thread::sleep(Duration::from_millis(16));
        saves.extend(replaced(&recorder.take()));
    }
    let last_change = Instant::now();
    // quiet-only: the ceiling saves about once a second through a burst.
    time::quiet_only(
        "saves in a 5 s burst (bound 3 to 7)",
        (3..=7).contains(&saves.len()),
        saves.len(),
    );
    let end = wait_for_save(&recorder);
    let last = *end.first().expect("the last change was never saved");
    // quiet-only: the last change saves within its quiet period and a write.
    time::quiet_only(
        "the last change saved after it (bound 2 s)",
        last.duration_since(last_change) < Duration::from_secs(2),
        last.duration_since(last_change),
    );
    // That save may be a ceiling save that began before the last change;
    // the quiet one after it brings the last value.
    assert!(
        eventually(|| saved_size(&dir) == Some(u64::from(n))),
        "the last change never reached the file"
    );
}

/// A writer stuck inside one store's `update` holds up neither the thread
/// nor another store's flush: the thread never waits on a value's lock, so
/// the other store's flush saves while the writer still holds its store;
/// the held store's own flush saves once it is free. No clock: the writer
/// is released only after the other flush has answered.
#[test]
fn a_stuck_writer_holds_up_no_other_store() {
    let dir = TempDir::new("stuck-writer");
    let (stuck, _) = open::<Prefs>(&dir);
    let other_dir = TempDir::new("stuck-writer-other");
    let (other, _) = open::<Prefs>(&other_dir);
    stuck.set(prefs("dark", 1));
    let writer = stuck.clone();
    let (entered, entered_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let held = thread::spawn(move || {
        writer.update(|p| {
            entered.send(()).expect("signal");
            release_rx.recv().expect("the release");
            p.font_size = 2;
        });
    });
    entered_rx.recv().expect("the writer started");
    // The held store's own flush makes the thread meet its held lock.
    let flusher = stuck.clone();
    let flushing = thread::spawn(move || flusher.flush(WALL));
    thread::sleep(Duration::from_millis(50));
    other.set(prefs("dusk", 17));
    let answered = other.flush(WALL);
    release.send(()).expect("release the writer");
    held.join().expect("the writer");
    assert_eq!(
        answered,
        Flushed::Saved,
        "another store's flush was held up by a stuck writer"
    );
    assert_eq!(flushing.join().expect("the flusher"), Flushed::Saved);
    assert_eq!(saved_size(&dir), Some(2));
}

/// A `touch` takes no lock a save holds: while a save's pull is held, a
/// touch on another thread returns. The save under way read its change
/// count before its pull, so the store stays unsaved after it, and the next
/// flush runs the pull again and writes what the source holds then (a save
/// that read its count after the pull would take the touch as saved, and
/// the file would keep 1). No clock decides: the pull is let go only after
/// the touch returned, or the wait for it gave up. The waits are long, as
/// they only end a failing run (a touch that waits for the pull waits for
/// good): the pull waits longer than the touch's wait, so a touch that
/// waited cannot return in time when the pull gives up.
#[test]
fn a_touch_does_not_wait_for_a_save() {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Mutex, PoisonError};

    let dir = TempDir::new("touch-no-wait");
    let source = Arc::new(AtomicU32::new(1));
    let (entered, entered_rx) = mpsc::channel::<()>();
    let (let_go, let_go_rx) = mpsc::channel::<()>();
    let gate = Mutex::new(Some((entered, let_go_rx)));
    let read = Arc::clone(&source);
    let pull: crate::Pull<Prefs> = Box::new(move |p| {
        p.font_size = read.load(Ordering::Relaxed);
        // The first pull waits for the test; the ones after pass.
        let first = gate.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some((entered, let_go)) = first {
            entered.send(()).expect("the test waits");
            let_go
                .recv_timeout(Duration::from_mins(2))
                .expect("the test lets the pull go");
        }
    });
    let (store, _) = Store::<Prefs>::open_with_pull(dir.path(), manual(), pull).expect("open");
    store.touch();
    let for_flush = store.clone();
    let flushing = thread::spawn(move || for_flush.flush(Duration::from_mins(3)));
    entered_rx
        .recv_timeout(Duration::from_mins(1))
        .expect("a save's pull started");
    source.store(2, Ordering::Relaxed);
    let for_touch = store.clone();
    let (touched, touched_rx) = mpsc::channel::<()>();
    let touching = thread::spawn(move || {
        for_touch.touch();
        touched.send(()).expect("the test waits");
    });
    let returned = touched_rx.recv_timeout(Duration::from_mins(1)).is_ok();
    let_go.send(()).expect("let the pull go");
    touching.join().expect("the toucher");
    assert!(returned, "a touch waited for a save's pull");
    assert_eq!(
        flushing.join().expect("the flusher"),
        Flushed::Saved,
        "the held save"
    );
    // The held save may already be followed by the next one (a flush pass
    // that settles the folder's sync): either way the file ends at 2.
    let flushed = store.flush(Duration::from_mins(1));
    assert!(
        matches!(flushed, Flushed::Saved | Flushed::Clean),
        "{flushed:?}"
    );
    assert_eq!(
        envelope_of(&dir, "prefs.json")["data"]["font_size"],
        2,
        "the touch during the save was taken as saved by it"
    );
}

/// A save that is not the thread's own (here `save_now`) also ends the
/// busy mark the thread left. Here it is refused (a torn edit), so no
/// flush pass tries the store again: the flush answers the refusal at
/// once, never asking again until its bound.
#[test]
fn any_ended_attempt_clears_the_busy_mark() {
    let dir = TempDir::new("busy-mark");
    let (store, _) = open::<Prefs>(&dir);
    store.set(prefs("dark", 1));
    let writer = store.clone();
    let (entered, entered_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let held = thread::spawn(move || {
        writer.update(|p| {
            entered.send(()).expect("signal");
            release_rx.recv().expect("the release");
            p.font_size = 2;
        });
    });
    entered_rx.recv().expect("the writer started");
    assert_eq!(store.job().save(), Outcome::Busy);
    release.send(()).expect("release the writer");
    held.join().expect("the writer");
    let torn = panic::catch_unwind(AssertUnwindSafe(|| {
        store.update(|p| {
            p.font_size = 9;
            panic!("an edit that fails part way");
        });
    }));
    assert!(torn.is_err());
    assert!(store.save_now().is_err(), "a torn value was saved");
    // Timed in running time: a flush that asked again until its bound
    // would run [`WALL`] of it; a stopped run counts little.
    let (answer, waited) = time::counted(|| store.flush(WALL));
    assert_eq!(answer, Flushed::Failed(SaveError::Interrupted));
    assert!(
        waited < time::AT_ONCE,
        "the flush asked again until its bound ({waited:?} of running time)"
    );
}

/// A flush saves the change now and says so; a flush with nothing to save
/// says `Clean` at once, with no file-system call (in at most 10 µs: on the
/// timing check's strict list, asserted only there, [`time::strict`]).
#[test]
fn flush_saves_now_and_a_clean_flush_is_free() {
    let dir = TempDir::new("flush");
    let (store, _) = open::<Prefs>(&dir);
    store.set(prefs("dark", 13));
    assert_eq!(store.flush(WALL), Flushed::Saved);
    assert_eq!(envelope_of(&dir, "prefs.json")["data"]["font_size"], 13);
    let recorder = Recorder::new(dir.path());
    let mut fastest = Duration::MAX;
    for _ in 0..200 {
        let start = Instant::now();
        assert_eq!(store.flush(WALL), Flushed::Clean);
        fastest = fastest.min(start.elapsed());
    }
    assert!(recorder.take().is_empty());
    // quiet-only: a clean flush reads two atomics and returns.
    time::quiet_only(
        "the fastest of 200 clean flushes (bound 10 us)",
        fastest <= Duration::from_micros(10),
        fastest,
    );
    save(&store, prefs("dark", 14));
}

/// The counts of the bench rows `persist/set_first` and `persist/set_burst`
/// (design 1.12 §6): the change that makes a saved store unsaved wakes the
/// save thread once, and every set, update or touch after it, while the
/// store stays unsaved, wakes nothing. A save that begins makes the next
/// change wake it again.
#[test]
fn only_the_first_change_of_a_burst_wakes_the_thread() {
    let dir = TempDir::new("wakes");
    let (store, _) = open::<Prefs>(&dir);
    assert_eq!(store.wakes(), 0);
    store.set(prefs("dark", 12));
    assert_eq!(store.wakes(), 1);
    for n in 0..64 {
        store.set(prefs("dark", n));
        store.update(|p| p.font_size += 1);
        store.touch();
    }
    assert_eq!(store.wakes(), 1, "a change while unsaved woke the thread");
    save(&store, prefs("dim", 3));
    assert_eq!(store.wakes(), 1);
    store.set(prefs("dim", 4));
    assert_eq!(store.wakes(), 2, "the first change after a save");
}

/// A store for the list's test: never due, nothing to save.
struct Idle;

impl Job for Idle {
    fn due(&self, _: Tick, _: Mode) -> Due {
        Due::Idle
    }
    fn save(&self) -> Outcome {
        Outcome::Clean
    }
    fn unsaved(&self) -> Option<SaveError> {
        None
    }
    fn dir(&self) -> &Path {
        Path::new("")
    }
    fn file(&self) -> &Path {
        Path::new("")
    }
    fn wants_flush(&self) -> bool {
        false
    }
    fn carry_soon(&self) {}
    fn backoff(&self) -> Duration {
        Duration::ZERO
    }
    fn try_close(&self, _: bool) -> Closed {
        Closed::Yes
    }
}

fn idle() -> Arc<dyn Job> {
    Arc::new(Idle)
}

/// Whether `entry` is `job`'s.
fn names(entry: &Weak<dyn Job>, job: &Arc<dyn Job>) -> bool {
    std::ptr::addr_eq(entry.as_ptr(), Arc::as_ptr(job))
}

/// The save thread's list with no pass running (the thread parks while
/// every store is clean): a store opened and closed again and again leaves
/// one entry, not one per open, so the list neither grows nor reallocates;
/// stores closed together all leave at the next open; the live stores stay
/// listed, in their order.
#[test]
fn a_closed_stores_entry_leaves_the_list_at_the_next_open() {
    let mut jobs: Vec<Weak<dyn Job>> = Vec::new();
    let kept = idle();
    enlist(&mut jobs, Arc::downgrade(&kept));
    let mut reopened = idle();
    enlist(&mut jobs, Arc::downgrade(&reopened));
    let capacity = jobs.capacity();
    for _ in 0..1_000 {
        drop(reopened);
        reopened = idle();
        enlist(&mut jobs, Arc::downgrade(&reopened));
        assert_eq!(jobs.len(), 2, "a closed store's entry stayed listed");
    }
    assert_eq!(jobs.capacity(), capacity, "the list grew with the opens");
    assert!(names(&jobs[0], &kept) && names(&jobs[1], &reopened));

    let together: Vec<Arc<dyn Job>> = (0..8).map(|_| idle()).collect();
    for job in &together {
        enlist(&mut jobs, Arc::downgrade(job));
    }
    assert_eq!(jobs.len(), 10);
    drop(together);
    let last = idle();
    enlist(&mut jobs, Arc::downgrade(&last));
    assert_eq!(jobs.len(), 3, "stores closed together stayed listed");
    assert!(names(&jobs[0], &kept) && names(&jobs[1], &reopened) && names(&jobs[2], &last));
}
