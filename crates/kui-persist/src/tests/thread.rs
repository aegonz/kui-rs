//! The save thread itself, in real time: when it saves, and its flush.

use std::thread;
use std::time::{Duration, Instant};

use super::{Prefs, TempDir, envelope_of, open, prefs, save};
use crate::fs::Op;
use crate::shim::{Call, Recorder};
use crate::{Flushed, Store, StoreOptions};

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
    assert!(
        after >= Duration::from_millis(195) && after < Duration::from_millis(900),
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
        last.duration_since(last_change) < Duration::from_millis(1300),
        "the last change saved {:?} after it",
        last.duration_since(last_change)
    );
    thread::sleep(Duration::from_millis(50));
    assert_eq!(envelope_of(&dir, "prefs.json")["data"]["font_size"], n);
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
