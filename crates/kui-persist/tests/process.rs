//! The process-wide calls, in a process of their own: the save thread's
//! hook, `flush_all` (its bound and its failures included),
//! `save_all_soon`, the thread's backoff and its idle cost. One test, in
//! steps, since every step sees every store in the process.
//!
//! The library is built here without its tests' settings: an open waits
//! half a second for a closing store of its name, as in an app.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use kui_persist::{
    Access, Durability, Flushed, Persisted, Pull, ReadOnly, SaveError, Store, StoreOptions,
    flush_all, save_all_soon, save_thread_passes, set_thread_hook,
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

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Pulled {
    pulls: u32,
}

impl Persisted for Pulled {
    const NAME: &'static str = "pulled";
    const VERSION: u32 = 1;
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Ratio {
    value: f64,
}

impl Persisted for Ratio {
    const NAME: &'static str = "ratio";
    const VERSION: u32 = 1;
}

static HOOKED: AtomicBool = AtomicBool::new(false);

/// What the pull's nested flushes answered, and how long they took.
static NESTED: Mutex<Option<(Flushed, Flushed, Duration)>> = Mutex::new(None);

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

fn set_mode(dir: &Path, mode: u32) {
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).expect("set the mode");
}

/// Makes a folder read-only (0500) until dropped, so a failed assert
/// leaves no folder the cleanup cannot remove.
struct ReadOnlyMode<'a>(&'a Path);

impl<'a> ReadOnlyMode<'a> {
    fn set(dir: &'a Path) -> Self {
        set_mode(dir, 0o500);
        Self(dir)
    }
}

impl Drop for ReadOnlyMode<'_> {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
    }
}

/// Opens `T`'s store, trying again while the name's closing store still
/// holds it: on a loaded machine the pass that closes it can run later
/// than an open waits.
fn open_again<T: Persisted>(dir: &Path, options: StoreOptions) -> Store<T> {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        match Store::<T>::open(dir, options) {
            Ok((store, _)) => return store,
            Err(e) if Instant::now() < end => {
                assert!(matches!(e, kui_persist::OpenError::AlreadyOpen), "{e:?}");
            }
            Err(e) => panic!("open {}: {e:?}", T::NAME),
        }
    }
}

/// Whether a folder's mode stops this process writing in it (not as root).
fn modes_enforced(dir: &Path) -> bool {
    let probe = dir.join("mode-probe");
    std::fs::create_dir_all(&probe).expect("make the probe");
    set_mode(&probe, 0o500);
    let refused = File::create(probe.join("file")).is_err();
    set_mode(&probe, 0o700);
    let _ = std::fs::remove_dir_all(&probe);
    refused
}

/// The save thread's pass count once it stops moving: unchanged for
/// 100 ms, polled every 10 ms, at most 10 s. A loaded machine runs a pass
/// late; a fixed sleep would read it in the next step's count.
fn settled_passes() -> u64 {
    let end = Instant::now() + Duration::from_secs(10);
    let mut last = save_thread_passes();
    let mut since = Instant::now();
    loop {
        thread::sleep(Duration::from_millis(10));
        let now = save_thread_passes();
        if now != last {
            (last, since) = (now, Instant::now());
        } else if since.elapsed() >= Duration::from_millis(100) {
            return now;
        }
        assert!(
            Instant::now() < end,
            "the save thread's passes never settled"
        );
    }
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

    soon_reaches_only_the_held_store(dir, &settings, &view);
    a_flush_on_the_save_thread_returns_at_once(dir, &view, manual);
    flush_all_reports_failures(dir, settings, manual);
    idle_costs_nothing();
    a_nudge_wakes_the_thread_only_for_a_change(dir, &view);
    let ratio = flush_all_reports_a_lost_lock(dir, manual);
    a_changed_read_only_store_is_never_clean(dir, manual, &ratio);
}

fn soon_reaches_only_the_held_store(dir: &Path, settings: &Store<Settings>, view: &Store<View>) {
    // save_all_soon reaches a store whose value another thread holds once
    // it lets go, and only that store: another store's next change keeps
    // its quiet period. Meanwhile the thread backs off up to the held
    // store's ceiling (here an hour), not every few milliseconds.
    settings.set(Settings { size: 19 });
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let writer = settings.clone();
    let held = thread::spawn(move || {
        writer.update(|s| {
            s.size = 20;
            entered_tx.send(()).expect("say the value is held");
            release_rx.recv().expect("the release");
        });
    });
    entered.recv().expect("the writer holds the value");
    view.set(View { scroll: 50 });
    save_all_soon();
    assert!(
        wait_until(Duration::from_secs(3), || data(dir, "view")["scroll"] == 50),
        "save_all_soon did not save the free store"
    );
    view.set(View { scroll: 51 });
    let before = save_thread_passes();
    thread::sleep(Duration::from_millis(1500));
    let passes = save_thread_passes() - before;
    assert_eq!(
        data(dir, "view")["scroll"],
        50,
        "save_all_soon, carried for a held store, saved another store's next change at once"
    );
    assert!(
        passes <= 16,
        "{passes} passes in 1.5 s while one store's value was held"
    );
    release.send(()).expect("release the writer");
    held.join().expect("the writer");
    assert!(
        wait_until(Duration::from_secs(5), || data(dir, "settings")["size"]
            == 20),
        "save_all_soon never reached the store that was held"
    );
}

fn a_flush_on_the_save_thread_returns_at_once(
    dir: &Path,
    view: &Store<View>,
    manual: StoreOptions,
) {
    // A flush called on the save thread (here from a pull) returns at once:
    // the thread cannot wait for its own pass.
    view.set(View { scroll: 52 });
    let other = view.clone();
    let pull: Pull<Pulled> = Box::new(move |p| {
        let start = Instant::now();
        let all = flush_all(Duration::from_secs(3));
        let one = other.flush(Duration::from_secs(3));
        *NESTED.lock().expect("the record") = Some((all, one, start.elapsed()));
        p.pulls += 1;
    });
    let (pulled, _) = Store::<Pulled>::open_with_pull(dir, manual, pull).expect("open pulled");
    pulled.touch();
    assert_eq!(flush_all(Duration::from_secs(20)), Flushed::Saved);
    let (all, one, took) = NESTED
        .lock()
        .expect("the record")
        .take()
        .expect("the pull ran");
    assert_eq!(all, Flushed::TimedOut);
    assert_eq!(one, Flushed::TimedOut);
    assert!(
        took < Duration::from_secs(1),
        "a flush on the save thread waited {took:?}"
    );
    drop(pulled);
}

fn flush_all_reports_failures(dir: &Path, settings: Store<Settings>, manual: StoreOptions) {
    // flush_all's failures: a value that would not load back is refused,
    // and stays refused (no save is tried for it again), so every flush_all
    // until it changes says so; then a save the folder refuses; then a
    // change given up when its dropped store's name is opened again
    // (reported once).
    let (ratio, _) = Store::<Ratio>::open(dir, manual).expect("open ratio");
    ratio.set(Ratio { value: f64::NAN });
    let refused = Flushed::Failed(SaveError::WouldNotLoad);
    assert_eq!(flush_all(Duration::from_secs(10)), refused);
    assert_eq!(
        flush_all(Duration::from_secs(10)),
        refused,
        "the refusal was forgotten"
    );
    ratio.set(Ratio { value: 0.5 });
    assert_eq!(flush_all(Duration::from_secs(10)), Flushed::Saved);
    drop(ratio);
    if modes_enforced(dir) {
        let read_only = ReadOnlyMode::set(dir);
        settings.set(Settings { size: 21 });
        let refused = flush_all(Duration::from_secs(10));
        drop(read_only);
        assert_eq!(
            refused,
            Flushed::Failed(SaveError::Io(std::io::ErrorKind::PermissionDenied))
        );
        assert_eq!(flush_all(Duration::from_secs(10)), Flushed::Saved);
        assert_eq!(data(dir, "settings")["size"], 21);

        let read_only = ReadOnlyMode::set(dir);
        settings.set(Settings { size: 22 });
        drop(settings);
        let settings = open_again::<Settings>(dir, manual);
        let lost = flush_all(Duration::from_secs(10));
        drop(read_only);
        assert_eq!(settings.read(Clone::clone), Settings { size: 21 });
        assert_eq!(
            lost,
            Flushed::Failed(SaveError::Io(std::io::ErrorKind::PermissionDenied)),
            "the change given up was not reported"
        );
        assert_eq!(flush_all(Duration::from_secs(10)), Flushed::Clean);
        assert_eq!(data(dir, "settings")["size"], 21);
    } else {
        eprintln!("skipped flush_all's failures: folder modes are not enforced here (root?)");
    }
}

fn idle_costs_nothing() {
    // Idle costs nothing: with every store saved, the thread is parked with
    // no timeout.
    let flushed = flush_all(Duration::from_secs(10));
    assert!(
        matches!(flushed, Flushed::Saved | Flushed::Clean),
        "{flushed:?}"
    );
    let before = settled_passes();
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        save_thread_passes() - before,
        0,
        "the save thread woke while every store was idle"
    );
}

fn a_nudge_wakes_the_thread_only_for_a_change(dir: &Path, view: &Store<View>) {
    // With every store saved, save_all_soon wakes nothing: the thread runs
    // no pass for it. Each nudge comes with the thread parked (as an app's
    // does: a window covered or the app sent to the background), and its
    // time on the calling thread is printed.
    let flushed = flush_all(Duration::from_secs(10));
    assert!(
        matches!(flushed, Flushed::Saved | Flushed::Clean),
        "{flushed:?}"
    );
    let before = settled_passes();
    let mut took: Vec<Duration> = (0..40)
        .map(|_| {
            thread::sleep(Duration::from_millis(3));
            let start = Instant::now();
            save_all_soon();
            start.elapsed()
        })
        .collect();
    let passes = settled_passes() - before;
    took.sort_unstable();
    eprintln!(
        "a clean nudge: fastest {:?}, median {:?}, slowest {:?} over {}; save thread passes {passes}",
        took[0],
        took[took.len() / 2],
        took[took.len() - 1],
        took.len(),
    );
    assert_eq!(
        passes, 0,
        "save_all_soon woke the save thread with every store saved"
    );

    // With a change pending (its quiet period an hour), one nudge is one
    // pass, and it saves the change now.
    // The set's own wake runs a pass first (the change is not due for an
    // hour); the count is read once that pass is over.
    let unset = settled_passes();
    view.set(View { scroll: 60 });
    assert!(
        wait_until(Duration::from_secs(10), || save_thread_passes() > unset),
        "the set did not wake the save thread"
    );
    let before = settled_passes();
    save_all_soon();
    assert!(
        wait_until(Duration::from_secs(3), || data(dir, "view")["scroll"] == 60),
        "save_all_soon did not save the pending change"
    );
    assert_eq!(
        settled_passes() - before,
        1,
        "a nudge with a change pending is one pass"
    );
}

/// Takes a folder's lock as another instance would: the lock file at
/// `dir`, made new, and held while the file lives.
fn lock_as_another_instance(dir: &Path) -> File {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".kui-persist.lock"))
        .expect("the lock file");
    file.try_lock().expect("take the lock as another instance");
    file
}

fn flush_all_reports_a_lost_lock(dir: &Path, manual: StoreOptions) -> Store<Ratio> {
    // A folder whose lock file was replaced and is held by another
    // instance: its store's change is refused for good, and every flush_all
    // says so while the store is open; dropped, the change given up is
    // reported once, and kept for the next call while another failure is
    // the answer.
    let third = Folder(dir.join("third"));
    std::fs::create_dir_all(&third.0).expect("make the folder");
    let (lost, _) = Store::<Settings>::open(&third.0, manual).expect("open in the folder");
    lost.set(Settings { size: 40 });
    assert_eq!(flush_all(Duration::from_secs(10)), Flushed::Saved);
    std::fs::remove_file(third.0.join(".kui-persist.lock")).expect("remove the lock file");
    let other_instance = lock_as_another_instance(&third.0);
    lost.set(Settings { size: 41 });
    let lock_lost = Flushed::Failed(SaveError::LockLost);
    assert_eq!(flush_all(Duration::from_secs(10)), lock_lost);
    assert_eq!(flush_all(Duration::from_secs(10)), lock_lost, "forgotten");
    assert_eq!(data(&third.0, "settings")["size"], 40);

    // The dropped store's change is given up in the next flushing pass,
    // here the ratio store's flush.
    let (ratio, _) = Store::<Ratio>::open(dir, manual).expect("open ratio");
    drop(lost);
    ratio.set(Ratio { value: 0.75 });
    assert_eq!(ratio.flush(Duration::from_secs(10)), Flushed::Saved);
    ratio.set(Ratio { value: f64::NAN });
    assert_eq!(
        flush_all(Duration::from_secs(10)),
        Flushed::Failed(SaveError::WouldNotLoad)
    );
    ratio.set(Ratio { value: 0.25 });
    assert_eq!(
        flush_all(Duration::from_secs(10)),
        lock_lost,
        "the change given up was dropped while another failure was the answer"
    );
    assert_eq!(flush_all(Duration::from_secs(10)), Flushed::Clean);
    drop(other_instance);
    ratio
}

fn a_changed_read_only_store_is_never_clean(
    dir: &Path,
    manual: StoreOptions,
    ratio: &Store<Ratio>,
) {
    // A read-only store (another instance holds its folder) never has its
    // changes called saved: once one is changed, its flush and every
    // flush_all say so, for the rest of the run. Last, since it stays.
    let second = Folder(dir.join("second"));
    std::fs::create_dir_all(&second.0).expect("make the folder");
    let other_instance = lock_as_another_instance(&second.0);
    let (read_only, _) = Store::<Settings>::open(&second.0, manual).expect("open read-only");
    assert_eq!(
        read_only.access(),
        Access::ReadOnly(ReadOnly::OtherInstance)
    );
    assert_eq!(flush_all(Duration::from_secs(1)), Flushed::Clean);
    read_only.set(Settings { size: 30 });
    let unsaved = Flushed::Failed(SaveError::ReadOnly(ReadOnly::OtherInstance));
    assert_eq!(read_only.flush(Duration::from_secs(1)), unsaved);
    assert_eq!(flush_all(Duration::from_secs(1)), unsaved);
    // A failure to save comes first.
    ratio.set(Ratio { value: f64::NAN });
    assert_eq!(
        flush_all(Duration::from_secs(10)),
        Flushed::Failed(SaveError::WouldNotLoad)
    );
    ratio.set(Ratio { value: 0.5 });
    assert_eq!(flush_all(Duration::from_secs(10)), unsaved);
    drop(read_only);
    assert_eq!(flush_all(Duration::from_secs(1)), unsaved, "forgotten");
    drop(other_instance);
}
