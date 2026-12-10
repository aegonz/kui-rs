//! The save thread itself, in real time: when it saves, and its flush.

use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use super::{Prefs, TempDir, envelope_of, eventually, open, prefs, save, saved_size};
use crate::fs::Op;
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

fn quick() -> StoreOptions {
    StoreOptions {
        quiet: Duration::from_millis(20),
        ceiling: Duration::from_millis(100),
        ..StoreOptions::default()
    }
}

/// A save the thread refuses still leaves the next change to wake it: after
/// a torn update, a `set` is saved by the thread on its own, with no flush;
/// after a pull that panicked, a `touch` is, once the pull completes.
#[test]
fn a_refused_save_still_wakes_for_the_next_change() {
    let dir = TempDir::new("refused-wakes");
    let (store, _) = Store::<Prefs>::open(dir.path(), quick()).expect("open");
    store.set(prefs("dark", 13));
    assert!(eventually(|| saved_size(&dir) == Some(13)));
    let torn = panic::catch_unwind(AssertUnwindSafe(|| {
        store.update(|p| {
            p.font_size = 99;
            panic!("an edit that fails part way");
        });
    }));
    assert!(torn.is_err());
    store.touch();
    assert!(eventually(
        || store.last_error() == Some(SaveError::Interrupted)
    ));
    store.set(prefs("dusk", 17));
    assert!(
        eventually(|| saved_size(&dir) == Some(17)),
        "the change after a refused save was never saved"
    );
    drop(store);

    static FAIL: AtomicBool = AtomicBool::new(false);
    let dir = TempDir::new("refused-pull-wakes");
    let pull: crate::Pull<Prefs> = Box::new(|p| {
        assert!(!FAIL.load(Ordering::Relaxed), "the source failed");
        p.font_size = 21;
    });
    let (store, _) = Store::<Prefs>::open_with_pull(dir.path(), quick(), pull).expect("open");
    FAIL.store(true, Ordering::Relaxed);
    store.touch();
    assert!(eventually(
        || store.last_error() == Some(SaveError::Interrupted)
    ));
    FAIL.store(false, Ordering::Relaxed);
    store.touch();
    assert!(
        eventually(|| saved_size(&dir) == Some(21)),
        "the touch after a panicked pull was never saved"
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
