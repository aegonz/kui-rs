//! The save thread itself, in real time: when it saves, and its flush.

use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::{Prefs, TempDir, envelope_of, eventually, open, prefs, save, saved_size};
use crate::fs::Op;
use crate::saver::Outcome;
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

/// Waits up to `limit` for the store's file to be replaced; the times seen.
fn wait_for_save(recorder: &Recorder, limit: Duration) -> Vec<Instant> {
    let end = Instant::now() + limit;
    let mut seen = Vec::new();
    while Instant::now() < end {
        seen.extend(replaced(&recorder.take()));
        if !seen.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    seen
}

/// With the default options: a lone change saves about 200 ms after it; a
/// change every 16 ms for 5 s saves about once a second; and the last
/// change is saved at most 1 s plus one write after it.
#[test]
fn quiet_and_ceiling() {
    let dir = TempDir::new("quiet");
    let (store, _) = Store::<Prefs>::open(dir.path(), StoreOptions::default()).expect("open");
    let recorder = Recorder::new(dir.path());

    let start = Instant::now();
    store.set(prefs("dark", 1));
    let saves = wait_for_save(&recorder, Duration::from_secs(3));
    let after = saves
        .first()
        .expect("the lone change was never saved")
        .duration_since(start);
    // The upper bounds here only prove "soon, not never" (a loaded machine
    // runs late); the lower bound and the burst's count prove the timing.
    assert!(
        after >= Duration::from_millis(195) && after < Duration::from_millis(1500),
        "a lone change saved after {after:?}"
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
    assert!(
        (3..=7).contains(&saves.len()),
        "{} saves in a 5 s burst",
        saves.len()
    );
    let end = wait_for_save(&recorder, Duration::from_secs(3));
    let last = *end.first().expect("the last change was never saved");
    assert!(
        last.duration_since(last_change) < Duration::from_secs(2),
        "the last change saved {:?} after it",
        last.duration_since(last_change)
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
    let flushing = thread::spawn(move || flusher.flush(Duration::from_secs(30)));
    thread::sleep(Duration::from_millis(50));
    other.set(prefs("dusk", 17));
    let answered = other.flush(Duration::from_secs(5));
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
    let start = Instant::now();
    let answer = store.flush(Duration::from_secs(5));
    let waited = start.elapsed();
    assert_eq!(answer, Flushed::Failed(SaveError::Interrupted));
    assert!(
        waited < Duration::from_secs(3),
        "the flush asked again until its bound ({waited:?})"
    );
}

/// A flush saves the change now and says so; a flush with nothing to save
/// says `Clean` at once, with no file-system call (in at most 10 µs).
#[test]
fn flush_saves_now_and_a_clean_flush_is_free() {
    let dir = TempDir::new("flush");
    let (store, _) = open::<Prefs>(&dir);
    store.set(prefs("dark", 13));
    assert_eq!(store.flush(Duration::from_secs(10)), Flushed::Saved);
    assert_eq!(envelope_of(&dir, "prefs.json")["data"]["font_size"], 13);
    let recorder = Recorder::new(dir.path());
    let mut fastest = Duration::MAX;
    for _ in 0..200 {
        let start = Instant::now();
        assert_eq!(store.flush(Duration::from_secs(1)), Flushed::Clean);
        fastest = fastest.min(start.elapsed());
    }
    assert!(recorder.take().is_empty());
    assert!(
        fastest <= Duration::from_micros(10),
        "a clean flush took {fastest:?}"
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
