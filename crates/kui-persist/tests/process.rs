//! The process-wide calls, in a process of their own: the save thread's
//! hook, `flush_all` (its bound included) and `save_all_soon`. One test,
//! in steps, since every step sees every store in the process.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use kui_persist::{
    Durability, Flushed, Persisted, Store, StoreOptions, flush_all, save_all_soon, set_thread_hook,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Settings {
    size: u32,
}

impl Persisted for Settings {
    const NAME: &'static str = "settings";
    const VERSION: u32 = 1;
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct View {
    scroll: u32,
}

impl Persisted for View {
    const NAME: &'static str = "view";
    const VERSION: u32 = 1;
}

static HOOKED: AtomicBool = AtomicBool::new(false);

/// Records that it ran on the save thread, then panics: a hook that panics
/// must not take the thread's saves with it.
fn hook() {
    HOOKED.store(
        thread::current().name() == Some("kui-persist"),
        Ordering::Release,
    );
    panic!("a hook that panics");
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn data(dir: &Path, name: &str) -> serde_json::Value {
    let bytes = std::fs::read(dir.join(format!("{name}.json"))).expect("the file");
    serde_json::from_slice::<serde_json::Value>(&bytes).expect("JSON")["data"].clone()
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    done()
}

#[test]
fn flush_all_save_all_soon_and_the_thread_hook() {
    let folder =
        Folder(std::env::temp_dir().join(format!("kui-persist-process-{}", std::process::id())));
    let dir = folder.0.as_path();
    let hour = Duration::from_hours(1);
    let manual = StoreOptions {
        quiet: hour,
        ceiling: hour,
        ..StoreOptions::default()
    };

    // Before any store: nothing to flush, and the hook can still be set.
    assert_eq!(flush_all(Duration::from_secs(1)), Flushed::Clean);
    assert!(set_thread_hook(hook));
    let (settings, _) = Store::<Settings>::open(dir, manual).expect("open settings");
    let (view, _) = Store::<View>::open(
        dir,
        StoreOptions {
            durability: Durability::Barrier,
            ..manual
        },
    )
    .expect("open view");
    assert!(
        !set_thread_hook(hook),
        "a hook was taken after the thread was made"
    );
    assert!(
        wait_until(Duration::from_secs(2), || HOOKED.load(Ordering::Acquire)),
        "the hook did not run on the save thread"
    );

    // flush_all writes every store, now, whatever its quiet period.
    settings.set(Settings { size: 12 });
    view.set(View { scroll: 40 });
    assert_eq!(flush_all(Duration::from_secs(10)), Flushed::Saved);
    assert_eq!(data(dir, "settings")["size"], 12);
    assert_eq!(data(dir, "view")["scroll"], 40);

    // Clean: at once, in at most 10 µs.
    let mut fastest = Duration::MAX;
    for _ in 0..200 {
        let start = Instant::now();
        assert_eq!(flush_all(Duration::from_secs(1)), Flushed::Clean);
        fastest = fastest.min(start.elapsed());
    }
    assert!(
        fastest <= Duration::from_micros(10),
        "a clean flush took {fastest:?}"
    );

    // save_all_soon skips the quiet period.
    settings.set(Settings { size: 13 });
    save_all_soon();
    assert!(
        wait_until(Duration::from_secs(3), || data(dir, "settings")["size"]
            == 13),
        "save_all_soon did not save"
    );

    // A write that holds a store's lock cannot hold the flush past its
    // bound; the file keeps its last good save, and the other stores are
    // saved first.
    settings.set(Settings { size: 14 });
    let writer = settings.clone();
    let held = thread::spawn(move || {
        writer.update(|s| {
            s.size = 15;
            thread::sleep(Duration::from_millis(700));
        });
    });
    thread::sleep(Duration::from_millis(50));
    view.set(View { scroll: 41 });
    let start = Instant::now();
    assert_eq!(flush_all(Duration::from_millis(200)), Flushed::TimedOut);
    let waited = start.elapsed();
    // Bounded, not precise: a loaded machine wakes the waiter late.
    assert!(
        waited < Duration::from_millis(600),
        "flush_all waited {waited:?}"
    );
    // Saved within the bound, not after the writer lets go (at 700 ms).
    assert_eq!(
        data(dir, "view")["scroll"],
        41,
        "a stuck writer of one store kept another from saving"
    );
    assert_eq!(
        settings.flush(Duration::from_millis(100)),
        Flushed::TimedOut
    );
    held.join().expect("the writer");
    // The thread tries the store again once the lock is free (and the
    // timed-out flush's later passes may have saved it), so this flush may
    // find it all saved already.
    let flushed = flush_all(Duration::from_secs(10));
    assert!(
        matches!(flushed, Flushed::Saved | Flushed::Clean),
        "{flushed:?}"
    );
    assert_eq!(data(dir, "settings")["size"], 15);
    // A bound too long to add to now waits with none, and does not panic.
    assert_eq!(flush_all(Duration::MAX), Flushed::Clean);
}
