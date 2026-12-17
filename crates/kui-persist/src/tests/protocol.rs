//! The save protocol through the tests' seam: the order of its calls, its
//! failures and crashes at each step, the fallbacks, and what a save skips.

use std::io;
use std::panic::{self, AssertUnwindSafe};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::time::{NO_HURRY, WALL};
use super::{
    Layout, Prefs, TempDir, bytes, envelope_bytes, eventually, manual, open, plant, prefs, save,
    wrote,
};
use crate::fs::Op;
use crate::saver::{self, Debt, Due, Mode, Outcome};
use crate::shim::{self, CrashPoint, Fault, Faults, Gate, Recorder};
use crate::store::{Saved, Sightings};
use crate::{
    Access, Durability, Flushed, Opened, Persisted, ReadOnly, SaveError, Store, StoreOptions, Why,
};

const ENOSPC: i32 = 28;
const ENOENT: i32 = 2;
/// `EINVAL`: how a volume refuses a sync it cannot make, on every Unix.
const EINVAL: i32 = 22;
/// `EPERM`: how a volume without hard links may refuse one, on every Unix.
const EPERM: i32 = 1;
#[cfg(target_vendor = "apple")]
const ENOTSUP: i32 = 45;
const EIO: i32 = 5;
#[cfg(target_vendor = "apple")]
const EWOULDBLOCK: i32 = 35;
#[cfg(not(target_vendor = "apple"))]
const EWOULDBLOCK: i32 = 11;

fn briefs(recorder: &Recorder) -> Vec<String> {
    recorder.take().iter().map(|call| call.brief()).collect()
}

/// The files `two_saves` leaves: `prefs.json` holds `b`, its `.bak` `a`.
fn two_saves(dir: &TempDir) -> (Store<Prefs>, Vec<u8>, Vec<u8>) {
    let (store, _) = open::<Prefs>(dir);
    save(&store, prefs("light", 11));
    save(&store, prefs("dark", 13));
    let main = bytes(dir, "prefs.json");
    let bak = bytes(dir, "prefs.json.bak");
    (store, main, bak)
}

/// The calls a save makes, in order: for `Full`, write, full sync, link,
/// rename, rename, folder sync; for `Barrier`, write, barrier, link,
/// rename, rename, and a flush then makes it durable with one full sync
/// and the folder's sync.
#[test]
fn sync_order() {
    let dir = TempDir::new("sync-order");
    let (store, _, _) = two_saves(&dir);
    let recorder = Recorder::new(dir.path());
    save(&store, prefs("dim", 15));
    assert_eq!(
        briefs(&recorder),
        [
            "LockId .kui-persist.lock",
            "Remove prefs.json.bak.tmp",
            "Remove prefs.json.tmp",
            "WriteNew prefs.json.tmp",
            "SyncFull prefs.json.tmp",
            "Link prefs.json -> prefs.json.bak.tmp",
            "Rename prefs.json.bak.tmp -> prefs.json.bak",
            "Rename prefs.json.tmp -> prefs.json",
            "SyncFolder .",
        ]
    );
    drop(store);

    let options = StoreOptions {
        durability: Durability::Barrier,
        ..manual()
    };
    let (store, _) = Store::<Prefs>::open(dir.path(), options).expect("open");
    recorder.take();
    store.set(prefs("dusk", 17));
    assert_eq!(store.save_now().expect("save"), Saved::Ordered);
    assert_eq!(
        briefs(&recorder),
        [
            "LockId .kui-persist.lock",
            "Remove prefs.json.bak.tmp",
            "Remove prefs.json.tmp",
            "WriteNew prefs.json.tmp",
            "SyncBarrier prefs.json.tmp",
            "Link prefs.json -> prefs.json.bak.tmp",
            "Rename prefs.json.bak.tmp -> prefs.json.bak",
            "Rename prefs.json.tmp -> prefs.json",
        ]
    );
    let flushed = store.flush(WALL);
    // Another test's flush may have made it durable first.
    assert!(
        matches!(flushed, crate::Flushed::Saved | crate::Flushed::Clean),
        "{flushed:?}"
    );
    assert_eq!(
        briefs(&recorder),
        ["SyncFull prefs.json", "SyncFolder ."],
        "one full sync, then the folder's"
    );
}

/// A set of a value equal to the file's makes no file-system call at all,
/// both after a save and after an open that loaded the file.
#[test]
fn equal_bytes_skip() {
    let dir = TempDir::new("equal-bytes");
    let (store, _, _) = two_saves(&dir);
    let recorder = Recorder::new(dir.path());
    store.set(prefs("dark", 13));
    assert!(!wrote(&store), "an equal value was written");
    assert!(briefs(&recorder).is_empty());
    assert!(store.job().due(saver::now(), Mode::default()) == Due::Idle);
    drop(store);

    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::Loaded);
    recorder.take();
    store.set(prefs("dark", 13));
    assert!(!wrote(&store));
    assert!(briefs(&recorder).is_empty());
    // The control: a different value writes.
    store.set(prefs("dark", 14));
    assert!(wrote(&store));
}

/// A floating-point value that cannot be written as JSON.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Gauge {
    level: f64,
}

impl Persisted for Gauge {
    const NAME: &'static str = "gauge";
    const VERSION: u32 = 1;
}

/// A value whose bytes would not load back (a NaN, written as `null`) is
/// never written: the file and its `.bak` stay, the error says why, and the
/// save is not tried again until the value changes.
#[test]
fn verify_before_replace() {
    let dir = TempDir::new("verify");
    let (store, _) = open::<Gauge>(&dir);
    save(&store, Gauge { level: 1.0 });
    save(&store, Gauge { level: 2.0 });
    let (main, bak) = (bytes(&dir, "gauge.json"), bytes(&dir, "gauge.json.bak"));
    store.set(Gauge { level: f64::NAN });
    let refused = store.save_now();
    assert_eq!(
        refused.map_err(|e| e.kind()),
        Err(io::ErrorKind::InvalidData)
    );
    assert_eq!(store.last_error(), Some(SaveError::WouldNotLoad));
    assert_eq!(bytes(&dir, "gauge.json"), main);
    assert_eq!(bytes(&dir, "gauge.json.bak"), bak);
    assert_eq!(
        dir.listing(),
        [".kui-persist.lock", "gauge.json", "gauge.json.bak"]
    );
    let flush = Mode {
        flushing: true,
        flush_all: true,
        soon: true,
    };
    assert_eq!(store.job().due(saver::now(), flush), Due::Idle, "retried");
    assert_eq!(store.job().unsaved(), Some(SaveError::WouldNotLoad));
    store.set(Gauge { level: 3.0 });
    assert!(wrote(&store));
    assert_eq!(store.last_error(), None);
}

/// Each step of the protocol failing with "no space" in turn: the previous
/// file and `.bak` stay, no temporary file is left, the error says so, and
/// the next save goes through.
#[test]
fn save_failure_keeps_previous() {
    // The last step fails after the `.bak` became the current file: the
    // `.bak` then holds that file (the generation before it is the one
    // given up), and the file stays.
    let steps = [
        (Op::Remove, 0, false),
        (Op::WriteNew, 0, false),
        (Op::SyncFull, 0, false),
        (Op::Link, 0, false),
        (Op::Rename, 0, false),
        (Op::Rename, 1, true),
    ];
    for (op, skip, bak_is_main) in steps {
        let dir = TempDir::new("no-space");
        let (store, main, bak) = two_saves(&dir);
        let faults = Faults::new(dir.path());
        faults.once(op, skip, Fault::Error(ENOSPC));
        store.set(prefs("dim", 15));
        assert!(store.save_now().is_err(), "{op:?} {skip}: saved");
        assert_eq!(
            store.last_error(),
            Some(SaveError::Io(io::ErrorKind::StorageFull)),
            "{op:?} {skip}"
        );
        assert_eq!(bytes(&dir, "prefs.json"), main, "{op:?} {skip}");
        let expected_bak = if bak_is_main { &main } else { &bak };
        assert_eq!(
            &bytes(&dir, "prefs.json.bak"),
            expected_bak,
            "{op:?} {skip}"
        );
        assert_eq!(
            dir.listing(),
            [".kui-persist.lock", "prefs.json", "prefs.json.bak"],
            "{op:?} {skip}"
        );
        faults.clear();
        assert!(wrote(&store), "{op:?} {skip}: no save after");
        assert_eq!(bytes(&dir, "prefs.json.bak"), main, "{op:?} {skip}");
        assert_eq!(store.last_error(), None);
    }
}

/// A failed save is tried again 5 s after it, then 30 s after the second
/// failure, then not until a change or a flush; a change starts over.
#[test]
fn retries_after_5_and_30_seconds() {
    let dir = TempDir::new("retries");
    let (store, _, _) = two_saves(&dir);
    let faults = Faults::new(dir.path());
    faults.always(Op::WriteNew, Fault::Error(ENOSPC));
    store.set(prefs("dim", 15));
    let job = store.job();
    let flush = Mode {
        flushing: true,
        flush_all: true,
        soon: false,
    };
    let mut waits = Vec::new();
    for _ in 0..3 {
        let before = saver::now();
        assert!(store.save_now().is_err());
        let after = saver::now();
        // Read at `before`: the wait counts from the failure, inside the
        // save, so the retry is after `before` however long a stop between
        // the reads; and the wait lies between `when - after` and
        // `when - before`.
        match job.due(before, Mode::default()) {
            Due::At(when) => {
                let wait = [5, 30].into_iter().find(|&secs| {
                    let wait = saver::ticks(std::time::Duration::from_secs(secs));
                    when - after <= wait && wait <= when - before
                });
                waits.push(wait.unwrap_or_else(|| {
                    panic!("a wait of {} to {} ticks", when - after, when - before)
                }));
                assert_eq!(job.due(when, Mode::default()), Due::Now);
            }
            Due::Idle => waits.push(0),
            Due::Now => panic!("retried at once"),
        }
        assert_eq!(job.due(after, flush), Due::Now, "a flush retries");
    }
    assert_eq!(waits, [5, 30, 0]);
    let soon = Mode {
        soon: true,
        ..Mode::default()
    };
    assert_eq!(
        job.due(saver::now(), soon),
        Due::Idle,
        "save_all_soon retried"
    );
    store.set(prefs("dim", 16));
    assert!(matches!(job.due(saver::now(), Mode::default()), Due::At(_)));
    assert!(store.save_now().is_err());
    assert!(matches!(job.due(saver::now(), Mode::default()), Due::At(_)));
    faults.clear();
    assert!(wrote(&store));
}

/// A crash at each step of the protocol (the call never made, nothing
/// tidied after) leaves a file that loads as the previous or the new
/// value; a save then runs again and succeeds.
#[test]
fn crash_points() {
    let steps = [
        (Op::Remove, 0, false),
        (Op::Remove, 1, false),
        (Op::WriteNew, 0, false),
        (Op::SyncFull, 0, false),
        (Op::Link, 0, false),
        (Op::Rename, 0, false),
        (Op::Rename, 1, false),
        (Op::SyncFolder, 0, true),
    ];
    for (op, skip, replaced) in steps {
        let dir = TempDir::new("crash");
        let (store, main, _) = two_saves(&dir);
        let faults = Faults::new(dir.path());
        faults.once(op, skip, Fault::Crash);
        store.set(prefs("dim", 15));
        let crashed = panic::catch_unwind(AssertUnwindSafe(|| store.save_now()));
        let payload = crashed.expect_err("no crash");
        assert!(payload.is::<CrashPoint>(), "{op:?} {skip}");
        store.abandon();
        faults.clear();

        let (store, opened) = open::<Prefs>(&dir);
        assert_eq!(opened, Opened::Loaded, "{op:?} {skip}");
        let expected = if replaced {
            prefs("dim", 15)
        } else {
            prefs("dark", 13)
        };
        assert_eq!(store.read(Clone::clone), expected, "{op:?} {skip}");
        if !replaced {
            assert_eq!(bytes(&dir, "prefs.json"), main, "{op:?} {skip}");
        }
        save(&store, prefs("dusk", 17));
        drop(store);
        assert_eq!(
            open::<Prefs>(&dir).0.read(Clone::clone),
            prefs("dusk", 17),
            "{op:?} {skip}"
        );
    }
}

/// A stale `.bak.tmp` does not stop a save; a volume that refuses hard
/// links still saves, its previous file renamed to the `.bak`, and a crash
/// between that rename and the next leaves the `.bak` for the load.
#[test]
fn stale_bak_tmp_and_no_link() {
    let dir = TempDir::new("no-link");
    let (store, main, _) = two_saves(&dir);
    plant(&dir, "prefs.json.bak.tmp", b"stale");
    save(&store, prefs("dim", 15));
    assert_eq!(bytes(&dir, "prefs.json.bak"), main);
    let main = bytes(&dir, "prefs.json");

    let faults = Faults::new(dir.path());
    faults.always(Op::Link, Fault::Error(EPERM));
    let recorder = Recorder::new(dir.path());
    save(&store, prefs("dusk", 17));
    assert!(
        briefs(&recorder).contains(&"Rename prefs.json -> prefs.json.bak".to_owned()),
        "no rename fallback"
    );
    assert_eq!(bytes(&dir, "prefs.json.bak"), main);
    let main = bytes(&dir, "prefs.json");

    faults.once(Op::Rename, 1, Fault::Crash);
    store.set(prefs("dawn", 19));
    let crashed = panic::catch_unwind(AssertUnwindSafe(|| store.save_now()));
    assert!(crashed.expect_err("no crash").is::<CrashPoint>());
    store.abandon();
    faults.clear();
    assert!(!dir.file("prefs.json").exists());
    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::FromBackup(Why::Missing));
    assert_eq!(store.read(Clone::clone), prefs("dusk", 17));
    assert_eq!(bytes(&dir, "prefs.json.bak"), main);
}

/// On a volume without hard links a migrated original is kept aside as a
/// copy, made whole in a temporary file first.
#[test]
fn the_aside_is_copied_where_links_are_refused() {
    let dir = TempDir::new("aside-copy");
    let original = envelope_bytes("layout", 1, &json!({"size": 12}));
    plant(&dir, "layout.json", &original);
    let (store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Migrated { from: 1 });
    let faults = Faults::new(dir.path());
    faults.always(Op::Link, Fault::Error(EPERM));
    let recorder = Recorder::new(dir.path());
    store.update(|layout| layout.font_size = 13);
    assert!(wrote(&store));
    let calls = briefs(&recorder);
    assert!(
        calls.contains(&"WriteNew layout.v1.json.tmp".to_owned()),
        "{calls:?}"
    );
    assert!(
        calls.contains(&"Rename layout.v1.json.tmp -> layout.v1.json".to_owned()),
        "{calls:?}"
    );
    assert_eq!(bytes(&dir, "layout.v1.json"), original);
    assert_eq!(bytes(&dir, "layout.json.bak"), original);
}

/// A full sync the volume refuses falls back to a plain `fsync`, and so
/// does a refused barrier; a sync that fails for another reason fails the
/// save.
#[cfg(target_vendor = "apple")]
#[test]
fn a_refused_sync_falls_back_to_fsync() {
    let dir = TempDir::new("sync-refused");
    let (store, _, _) = two_saves(&dir);
    let faults = Faults::new(dir.path());
    faults.once(Op::SyncFull, 0, Fault::Error(ENOTSUP));
    let recorder = Recorder::new(dir.path());
    save(&store, prefs("dim", 15));
    let calls = briefs(&recorder);
    assert!(
        calls.contains(&"SyncPlain prefs.json.tmp".to_owned()),
        "{calls:?}"
    );
    faults.once(Op::SyncFull, 0, Fault::Error(EIO));
    store.set(prefs("dusk", 17));
    assert!(
        store.save_now().is_err(),
        "an I/O error was taken for a refusal"
    );
    faults.clear();
    drop(store);

    let options = StoreOptions {
        durability: Durability::Barrier,
        ..manual()
    };
    let (store, _) = Store::<Prefs>::open(dir.path(), options).expect("open");
    faults.once(Op::SyncBarrier, 0, Fault::Error(ENOTSUP));
    store.set(prefs("dawn", 19));
    assert_eq!(store.save_now().expect("save"), Saved::Ordered);
    let calls = briefs(&recorder);
    assert!(
        calls.contains(&"SyncPlain prefs.json.tmp".to_owned()),
        "{calls:?}"
    );
}

/// A folder lock that fails for another reason than another instance
/// leaves the store a writer, unguarded; one another holder has makes it
/// read-only.
#[test]
fn lock_failures_by_kind() {
    let dir = TempDir::new("lock-kinds-a");
    let faults = Faults::new(dir.path());
    faults.once(Op::Lock, 0, Fault::Error(EIO));
    let (store, _) = open::<Prefs>(&dir);
    assert!(
        matches!(store.access(), Access::Unlocked(_)),
        "{:?}",
        store.access()
    );

    let dir = TempDir::new("lock-kinds-b");
    let faults = Faults::new(dir.path());
    faults.once(Op::Lock, 0, Fault::Error(EWOULDBLOCK));
    let (store, _) = open::<Prefs>(&dir);
    assert_eq!(store.access(), Access::ReadOnly(ReadOnly::OtherInstance));
}

/// An `update` that panics part way leaves a value that is not saved on its
/// own; the next write that completes is.
#[test]
fn a_torn_update_is_not_saved() {
    let dir = TempDir::new("torn");
    let (store, main, _) = two_saves(&dir);
    let torn = panic::catch_unwind(AssertUnwindSafe(|| {
        store.update(|p| {
            p.font_size = 99;
            panic!("an edit that fails part way");
        });
    }));
    assert!(torn.is_err());
    store.set(prefs("dark", 14));
    store.update(|p| p.theme = "half".to_owned());
    // The control first: a completed write after a set saves.
    assert!(wrote(&store));
    let saved = bytes(&dir, "prefs.json");

    let torn = panic::catch_unwind(AssertUnwindSafe(|| {
        store.update(|p| {
            p.font_size = 99;
            panic!("an edit that fails part way");
        });
    }));
    assert!(torn.is_err());
    // The panic left no completed change, but the store was dirty from one
    // before it: still the half-made value is not saved.
    store.touch();
    let refused = store.save_now();
    assert_eq!(
        refused.map_err(|e| e.kind()),
        Err(io::ErrorKind::InvalidData)
    );
    assert_eq!(store.last_error(), Some(SaveError::Interrupted));
    // An update builds on the half-made value: it does not lift the tear.
    store.update(|p| p.font_size = 15);
    assert!(
        store.save_now().is_err(),
        "a completed update lifted the tear"
    );
    assert_eq!(store.last_error(), Some(SaveError::Interrupted));
    assert_eq!(bytes(&dir, "prefs.json"), saved);
    assert_ne!(saved, main);
    store.set(prefs("dusk", 17));
    assert!(wrote(&store));
}

/// A pull runs just before each save, under the store's lock, and `touch`
/// makes a save run it; a pull that panics leaves the value unsaved.
#[test]
fn the_pull_runs_before_each_save() {
    use std::sync::atomic::{AtomicU32, Ordering};
    static SOURCE: AtomicU32 = AtomicU32::new(7);
    let dir = TempDir::new("pull");
    let pull: crate::Pull<Prefs> = Box::new(|p| {
        let size = SOURCE.load(Ordering::Relaxed);
        assert!(size != 0, "the source failed");
        p.font_size = size;
    });
    let (store, _) = Store::<Prefs>::open_with_pull(dir.path(), manual(), pull).expect("open");
    assert!(!wrote(&store), "saved with no change");
    store.touch();
    assert!(wrote(&store));
    assert_eq!(
        super::envelope_of(&dir, "prefs.json")["data"]["font_size"],
        7
    );
    SOURCE.store(0, Ordering::Relaxed);
    store.touch();
    assert!(store.save_now().is_err());
    assert_eq!(store.last_error(), Some(SaveError::Interrupted));
    // The next pull that completes re-derives what it writes: a touch is
    // enough.
    SOURCE.store(9, Ordering::Relaxed);
    store.touch();
    assert!(wrote(&store));
    assert_eq!(
        super::envelope_of(&dir, "prefs.json")["data"]["font_size"],
        9
    );
}

/// The last handle dropping hands a change not yet saved to the save
/// thread, which saves it: the drop itself makes no file-system call. An
/// open of the same name at once waits for that save and loads it. A store
/// dropped clean closes with no call, and abandoning one (as a kill would)
/// saves nothing but frees its name.
#[test]
fn the_last_handle_saves_what_is_unsaved() {
    let dir = TempDir::new("drop-saves");
    let (store, _) = open::<Prefs>(&dir);
    let other = store.clone();
    store.set(prefs("dark", 13));
    drop(store);
    assert!(
        !dir.file("prefs.json").exists(),
        "a clone was left and it saved"
    );
    let recorder = Recorder::new(dir.path());
    let here = std::thread::current().id();
    drop(other);
    assert!(
        eventually(|| super::saved_size(&dir) == Some(13)),
        "the dropped change was never saved"
    );
    let calls = recorder.take();
    assert!(
        calls.iter().all(|call| call.thread != here),
        "the drop made file-system calls: {calls:?}"
    );

    let (store, _) = open::<Prefs>(&dir);
    store.set(prefs("dusk", 17));
    drop(store);
    let (store, _) = open::<Prefs>(&dir);
    assert_eq!(store.read(Clone::clone), prefs("dusk", 17));

    recorder.take();
    drop(store);
    assert!(briefs(&recorder).is_empty());

    let (store, _) = open::<Prefs>(&dir);
    store.set(prefs("dawn", 19));
    store.abandon();
    assert_eq!(open::<Prefs>(&dir).0.read(Clone::clone), prefs("dusk", 17));
}

/// A dropped store whose final save fails is given up when its name is
/// opened again: the open loads the last good file, and the loss is kept
/// for the next flush of every store to report.
#[test]
fn a_reopen_gives_up_a_failing_final_save() {
    let dir = TempDir::new("drop-fails");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 13));
    let faults = Faults::new(dir.path());
    faults.always(Op::WriteNew, Fault::Error(ENOSPC));
    store.set(prefs("dusk", 17));
    drop(store);
    let (store, _) = open::<Prefs>(&dir);
    faults.clear();
    assert_eq!(store.read(Clone::clone), prefs("dark", 13));
    let file = shim::canonical(dir.path()).join("prefs.json");
    assert_eq!(
        saver::lost(&file),
        Some(SaveError::Io(io::ErrorKind::StorageFull))
    );
}

/// A change given up as its store closes is listed as lost before the
/// store leaves the count of unsaved stores: a flush of every store on
/// another thread reads the count first and the list after, so at no
/// instant does it find the count at 0 and the list empty, and answer
/// Clean, while the change is being given up.
#[test]
fn a_change_given_up_is_listed_before_its_store_leaves_the_count() {
    let dir = TempDir::new("lost-first");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 13));
    let faults = Faults::new(dir.path());
    faults.always(Op::WriteNew, Fault::Error(ENOSPC));
    store.set(prefs("dusk", 17));
    drop(store);
    let (store, _) = open::<Prefs>(&dir);
    faults.clear();
    assert_eq!(store.read(Clone::clone), prefs("dark", 13));
    let file = shim::canonical(dir.path()).join("prefs.json");
    assert_eq!(
        saver::listed_when_left(&file),
        [true],
        "the store left the count before its loss was listed"
    );
    assert_eq!(
        saver::lost(&file),
        Some(SaveError::Io(io::ErrorKind::StorageFull))
    );
}

/// A store whose last handle dropped with a change unsaved stays on the
/// save thread's list while it closes: another store's open, which drops
/// the entries of stores that are gone, keeps it, and a later pass saves
/// it. Its first save fails (a full disk), so it waits, held by the
/// thread's closing list alone, while the other store opens.
#[test]
fn a_closing_store_keeps_its_entry_through_another_open() {
    let dir = TempDir::new("closing-kept");
    let other_dir = TempDir::new("closing-kept-other");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 13));
    let recorder = Recorder::new(dir.path());
    let faults = Faults::new(dir.path());
    faults.once(Op::WriteNew, 0, Fault::Error(ENOSPC));
    store.set(prefs("dusk", 17));
    drop(store);
    assert!(
        eventually(|| recorder.take().iter().any(|call| call.op == Op::WriteNew)),
        "the closing store's save never ran"
    );
    // The pass that tried it lets it go as it ends.
    std::thread::sleep(std::time::Duration::from_millis(50));
    let (other, _) = open::<Prefs>(&other_dir);
    // A flush pass saves a closing store now, a failed save included.
    let _ = saver::flush(WALL, false);
    assert!(
        eventually(|| super::saved_size(&dir) == Some(17)),
        "the closing store's change was never saved"
    );
    drop(other);
}

/// A save that panics past the store's own guards (here at a crash point
/// in a file-system call) backs off as a failed write: tried again after
/// 5 s, not at once in a loop.
#[test]
fn a_panicking_save_backs_off() {
    let dir = TempDir::new("save-panics");
    let (store, _, _) = two_saves(&dir);
    let faults = Faults::new(dir.path());
    faults.always(Op::WriteNew, Fault::Crash);
    store.set(prefs("dim", 15));
    let job = store.job();
    let before = saver::now();
    assert_eq!(job.save(), Outcome::Failed(SaveError::Interrupted));
    let after = saver::now();
    assert_eq!(store.last_error(), Some(SaveError::Interrupted));
    // The failure is timed inside the save, so its retry is 5 s after a
    // time between the two reads, however long a stop between them: read
    // at `before`, it is still ahead.
    let retry = saver::ticks(std::time::Duration::from_secs(5));
    match job.due(before, Mode::default()) {
        // The 5 s retry, not the store's hour-long quiet period.
        Due::At(when) => assert!(
            when - after <= retry && retry <= when - before,
            "not the retry's wait: {} to {} ticks",
            when - after,
            when - before
        ),
        other => panic!("{other:?}"),
    }
    faults.clear();
    assert!(wrote(&store));
}

/// A change after a save that panicked part way opens a new burst, whose
/// ceiling runs from its own first sighting, not from that of the burst
/// the save took: the save's first step closed it before the write that
/// panicked. (The panic arm closes it again, for a burst another thread
/// saw between the unwind and the arm; no test can place that look.)
#[test]
fn a_change_after_a_panicking_save_is_timed_afresh() {
    let hour = std::time::Duration::from_hours(1);
    let ceiling = saver::ticks(hour);
    let options = StoreOptions {
        quiet: 2 * hour,
        ceiling: hour,
        ..manual()
    };
    let dir = TempDir::new("panic-afresh");
    let (store, _) = Store::<Prefs>::open(dir.path(), options).expect("open");
    let faults = Faults::new(dir.path());
    faults.always(Op::WriteNew, Fault::Crash);
    store.set(prefs("dim", 15));
    let job = store.job();
    // The burst, seen by this look or the thread's wake: its ceiling.
    let first = match job.due(saver::now(), Mode::default()) {
        Due::At(when) => when,
        other => panic!("{other:?}"),
    };
    assert_eq!(job.save(), Outcome::Failed(SaveError::Interrupted));
    faults.clear();
    // A clock read strictly after the first burst's sighting.
    let seen = first - ceiling;
    let before = loop {
        let now = saver::now();
        if now > seen {
            break now;
        }
        std::hint::spin_loop();
    };
    store.set(prefs("dim", 16));
    match job.due(saver::now(), Mode::default()) {
        Due::At(when) => assert!(
            when >= before + ceiling,
            "the burst the panicking save took still times the ceiling"
        ),
        other => panic!("{other:?}"),
    }
    store.abandon();
}

/// A save that dies part way, after its first step closed the burst (here
/// at a crash point, which notes no failure), leaves the store timed from
/// the next look: its ceiling counts from that sighting, never from the
/// clock's start.
#[test]
fn a_save_that_dies_part_way_is_timed_from_the_next_look() {
    let hour = std::time::Duration::from_hours(1);
    let options = StoreOptions {
        quiet: 2 * hour,
        ceiling: hour,
        ..manual()
    };
    let dir = TempDir::new("died-part-way");
    let (store, _) = Store::<Prefs>::open(dir.path(), options).expect("open");
    let faults = Faults::new(dir.path());
    faults.always(Op::WriteNew, Fault::Crash);
    store.set(prefs("dim", 15));
    let crashed = panic::catch_unwind(AssertUnwindSafe(|| store.save_now()));
    assert!(crashed.expect_err("no crash").is::<CrashPoint>());
    faults.clear();
    match store.job().due(saver::now(), Mode::default()) {
        Due::At(when) => assert!(when > saver::ticks(hour), "timed from the clock's start"),
        other => panic!("{other:?}"),
    }
    store.abandon();
}

/// A change reads no clock: the save thread times the quiet period from
/// the first look that saw the newest change count, and the ceiling from
/// the first look that saw the burst. A look that finds no new change keeps
/// both; one that finds a new count starts the quiet period again; a
/// save's first step closes the burst, so the next one is timed afresh.
/// A look reads its own time after the mark, never the caller's (read
/// before it). The save thread may look too, at any pass: each sighting
/// lies between a clock read before the change and one after the look.
#[test]
fn the_save_thread_times_the_changes_it_sees() {
    let hour = std::time::Duration::from_hours(1);
    // A look at the caller's time `now`: when the store is due, and a
    // clock read after the look.
    let look = |job: &dyn crate::saver::Job, now| match job.due(now, Mode::default()) {
        Due::At(when) => (when, saver::now()),
        other => panic!("{other:?} at {now}"),
    };
    // A clock read strictly after `t`.
    let past = |t| loop {
        let now = saver::now();
        if now > t {
            break now;
        }
        std::hint::spin_loop();
    };
    // The quiet period, under a ceiling that never comes first.
    let quiet = saver::ticks(hour);
    let options = StoreOptions {
        quiet: hour,
        ceiling: 3 * hour,
        ..manual()
    };
    let dir = TempDir::new("sightings-quiet");
    let (store, _) = Store::<Prefs>::open(dir.path(), options).expect("open");
    let job = store.job();
    let before = saver::now();
    store.set(prefs("dim", 15));
    let (first, after) = look(job, saver::now());
    assert!(
        (before + quiet..=after + quiet).contains(&first),
        "the quiet period is not timed from the change's first sighting"
    );
    // On a clock that has moved on: a look that restamped would differ.
    let later = past(after);
    assert_eq!(
        look(job, later).0,
        first,
        "a look with no new change moved it"
    );
    // The burst is open: this change wakes nothing. The look is given a
    // time read before the change: its own, read after the mark, counts.
    let stale = saver::now();
    let before = past(stale);
    store.set(prefs("dim", 16));
    let (second, after) = look(job, stale);
    assert!(
        (before + quiet..=after + quiet).contains(&second),
        "a new change did not restart the quiet period at its sighting"
    );
    store.abandon();
    // The ceiling, under a quiet period that never comes first.
    let ceiling = saver::ticks(hour);
    let options = StoreOptions {
        quiet: 2 * hour,
        ceiling: hour,
        ..manual()
    };
    let dir = TempDir::new("sightings-ceiling");
    let (store, _) = Store::<Prefs>::open(dir.path(), options).expect("open");
    let job = store.job();
    let before = saver::now();
    store.set(prefs("dim", 15));
    let (first, after) = look(job, saver::now());
    assert!(
        (before + ceiling..=after + ceiling).contains(&first),
        "the ceiling is not timed from the burst's first sighting"
    );
    store.set(prefs("dim", 16));
    let later = past(after);
    assert_eq!(
        look(job, later).0,
        first,
        "a later change in the burst moved its ceiling"
    );
    // A save closes the burst; the next change opens a new one.
    assert!(store.save_now().is_ok());
    let before = saver::now();
    store.set(prefs("dim", 17));
    let (next, after) = look(job, saver::now());
    assert!(
        (before + ceiling..=after + ceiling).contains(&next),
        "the new burst's ceiling is not timed from its own first sighting"
    );
    store.abandon();
}

/// The save thread's timing, on a clock the test sets. A look stamps a new
/// change count (the quiet period) and a new burst (the ceiling) with a
/// clock read after the count, never the caller's earlier time, and decides
/// on that later time too; a look that sees nothing new reads no clock; a
/// save's first step starts the next burst's ceiling afresh. With a period
/// of zero, a change is due at its first sighting, however early the
/// caller's time.
#[test]
fn sightings_time_what_they_see() {
    let (quiet, ceiling) = (100, 1000);
    let no_clock = || -> u64 { panic!("a look with nothing new read the clock") };
    let mut seen = Sightings::default();
    // Count 1, first seen at 20, though the caller read 10.
    assert_eq!(seen.due(1, 10, quiet, ceiling, || 20), Due::At(120));
    assert_eq!(seen.due(1, 50, quiet, ceiling, no_clock), Due::At(120));
    assert_eq!(seen.due(1, 120, quiet, ceiling, no_clock), Due::Now);
    // Count 2: the quiet period starts again; the burst keeps its 20.
    assert_eq!(seen.due(2, 60, quiet, ceiling, || 70), Due::At(170));
    assert_eq!(seen.due(3, 1000, quiet, ceiling, || 1010), Due::At(1020));
    assert_eq!(seen.due(4, 1015, quiet, ceiling, || 1020), Due::Now);
    // A save began: count 5 opens a new burst, timed from its sighting.
    seen.close_burst();
    assert_eq!(seen.due(5, 2000, quiet, ceiling, || 2001), Due::At(2101));
    assert_eq!(seen.due(6, 2090, quiet, ceiling, || 2100), Due::At(2200));
    assert_eq!(seen.due(7, 2990, quiet, ceiling, || 2995), Due::At(3001));
    // A burst closed with its count unsaved (a save that died part way,
    // before it noted a failure; a failed one is timed by its retry): the
    // next look stamps the burst alone; the count keeps its quiet period.
    seen.close_burst();
    assert_eq!(seen.due(7, 3000, quiet, 10, || 3005), Due::At(3015));
    assert_eq!(seen.due(7, 3020, quiet, ceiling, no_clock), Due::At(3095));
    // Zero periods: due at the first sighting, though the caller's time
    // came before it.
    let mut seen = Sightings::default();
    assert_eq!(seen.due(1, 10, 0, ceiling, || 20), Due::Now);
    let mut seen = Sightings::default();
    assert_eq!(seen.due(1, 10, quiet, 0, || 20), Due::Now);
    assert_eq!(seen.due(2, 30, quiet, 0, || 40), Due::Now);
}

/// A folder sync the volume refuses falls back to a plain `fsync`, and one
/// refused even so counts as made: no debt is left for every flush to fail
/// on.
#[test]
fn a_refused_folder_sync_falls_back_and_owes_nothing() {
    let dir = TempDir::new("folder-refused");
    let (store, _, _) = two_saves(&dir);
    let faults = Faults::new(dir.path());
    faults.once(Op::SyncFolder, 0, Fault::Error(EINVAL));
    let recorder = Recorder::new(dir.path());
    store.set(prefs("dim", 15));
    assert_eq!(store.save_now().expect("save"), Saved::Durable);
    let calls = briefs(&recorder);
    assert!(calls.contains(&"SyncPlain .".to_owned()), "{calls:?}");
    faults
        .always(Op::SyncFolder, Fault::Error(EINVAL))
        .always(Op::SyncPlain, Fault::Error(EINVAL));
    store.set(prefs("dusk", 17));
    assert_eq!(store.save_now().expect("save"), Saved::Durable);
    assert_eq!(store.flush(WALL), crate::Flushed::Clean);
}

/// A flush whose barrier-written file is gone still syncs the folder, and
/// settles the debt.
#[test]
fn a_gone_file_still_has_its_folder_synced() {
    let dir = TempDir::new("owed-gone");
    let options = StoreOptions {
        durability: Durability::Barrier,
        ..manual()
    };
    let (store, _) = Store::<Prefs>::open(dir.path(), options).expect("open");
    store.set(prefs("dusk", 17));
    assert_eq!(store.save_now().expect("save"), Saved::Ordered);
    let faults = Faults::new(dir.path());
    faults.once(Op::SyncFull, 0, Fault::Error(ENOENT));
    let recorder = Recorder::new(dir.path());
    assert_eq!(store.flush(WALL), crate::Flushed::Saved);
    assert_eq!(briefs(&recorder), ["SyncFull prefs.json", "SyncFolder ."]);
    assert_eq!(store.flush(WALL), crate::Flushed::Clean);
}

/// A migrated original that cannot be kept aside fails the save, and here
/// only that step fails: the save goes no further, the aside stays owed,
/// and the next save that can keeps it.
#[test]
fn a_failed_aside_stays_owed() {
    let dir = TempDir::new("aside-owed");
    let original = envelope_bytes("layout", 1, &json!({"size": 12}));
    plant(&dir, "layout.json", &original);
    let (store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Migrated { from: 1 });
    let faults = Faults::new(dir.path());
    faults.once(Op::Link, 0, Fault::Error(EIO));
    store.update(|layout| layout.font_size = 13);
    let refused = store.save_now();
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(bytes(&dir, "layout.json"), original);
    assert!(!dir.file("layout.v1.json").exists());
    assert!(
        !dir.file("layout.json.bak").exists(),
        "the save went on past the failed aside"
    );
    assert!(wrote(&store));
    assert_eq!(bytes(&dir, "layout.v1.json"), original);
}

/// A barrier store with one ordered save made, owing its folder's syncs.
fn owing(dir: &TempDir) -> Store<Prefs> {
    let options = StoreOptions {
        durability: Durability::Barrier,
        ..manual()
    };
    let (store, _) = Store::<Prefs>::open(dir.path(), options).expect("open");
    store.set(prefs("dusk", 17));
    assert_eq!(store.save_now().expect("save"), Saved::Ordered);
    store
}

/// A flush whose owed full sync fails says so, and the debt stays; once
/// the sync can be made, the next flush makes it and answers Saved, and the
/// one after answers Clean.
#[test]
fn a_failed_owed_sync_stays_owed() {
    let dir = TempDir::new("owed-fails");
    let store = owing(&dir);
    let folder = shim::canonical(dir.path());
    let faults = Faults::new(dir.path());
    // Every try: a pass that began before the flush's own may try it too.
    faults.always(Op::SyncFull, Fault::Error(EIO));
    let eio = io::Error::from_raw_os_error(EIO).kind();
    assert_eq!(store.flush(WALL), Flushed::Failed(SaveError::Io(eio)));
    assert_eq!(
        saver::owed(&folder),
        Debt::Failed(eio),
        "the debt was dropped"
    );
    faults.clear();
    assert_eq!(store.flush(WALL), Flushed::Saved);
    assert_eq!(saver::owed(&folder), Debt::None);
    assert_eq!(store.flush(WALL), Flushed::Clean);
}

static SYNC_GATE: Gate = Gate::new();

/// A flush that starts while another flush is making the folder's owed
/// sync never answers Clean before that sync is made: the debt stays listed
/// while it is synced.
#[test]
fn a_flush_during_an_owed_sync_is_not_clean() {
    let dir = TempDir::new("owed-syncing");
    let store = owing(&dir);
    let faults = Faults::new(dir.path());
    faults.once(Op::SyncFull, 0, Fault::Hold(&SYNC_GATE));
    let opens = SYNC_GATE.opened_on_drop();
    let first = store.clone();
    let flushing = std::thread::spawn(move || first.flush(WALL));
    assert!(SYNC_GATE.arrived(NO_HURRY), "the owed sync was never made");
    let during = store.flush(std::time::Duration::from_millis(50));
    drop(opens);
    assert_eq!(flushing.join().expect("the first flush"), Flushed::Saved);
    assert_eq!(during, Flushed::TimedOut, "answered while the sync ran");
    assert_eq!(store.flush(WALL), Flushed::Clean);
}

/// A flush whose value was saved by a pass that settles nothing (a timed
/// pass, while the flush's own pass found the value held) makes one more
/// flush pass: the owed sync is made before it answers Saved.
#[test]
fn a_flush_makes_a_sync_owed_since_its_pass() {
    let dir = TempDir::new("owed-since");
    let store = owing(&dir);
    let recorder = Recorder::new(dir.path());
    assert_eq!(store.flush_after_saved(), Flushed::Saved);
    assert_eq!(
        saver::owed(&shim::canonical(dir.path())),
        Debt::None,
        "answered Saved with the sync still owed"
    );
    assert_eq!(briefs(&recorder), ["SyncFull prefs.json", "SyncFolder ."]);
}

/// A store whose change spent its retries (a disk that was full) is saved
/// at once when its last handle drops, once the disk has room: the drop
/// asks for a pass, as a flush does, and waits for no flush.
#[test]
fn a_dropped_store_with_spent_retries_saves_at_once() {
    let dir = TempDir::new("drop-spent");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 13));
    let faults = Faults::new(dir.path());
    faults.always(Op::WriteNew, Fault::Error(ENOSPC));
    store.set(prefs("dusk", 17));
    for _ in 0..3 {
        assert!(matches!(
            store.job().save(),
            Outcome::Failed(SaveError::Io(_))
        ));
    }
    assert_eq!(
        store.job().due(saver::now(), Mode::default()),
        Due::Idle,
        "retries were left"
    );
    faults.clear();
    drop(store);
    assert!(
        eventually(|| super::saved_size(&dir) == Some(17)),
        "the dropped change waited for a flush"
    );
}

/// A store found busy backs off on its own count: from 1 ms, doubling, up
/// to its ceiling but never under 64 ms; an attempt that gets the value
/// starts it over. A store held for long never stretches the first retry
/// of another store found busy once.
#[test]
fn each_store_backs_off_on_its_own() {
    let ms = std::time::Duration::from_millis;
    let backoffs = |store: &Store<Prefs>, n: usize| -> Vec<_> {
        (0..n).map(|_| store.job().backoff()).collect()
    };
    let wedged_dir = TempDir::new("backoff-wedged");
    let (wedged, _) = open::<Prefs>(&wedged_dir);
    let long = backoffs(&wedged, 21);
    assert_eq!(long[20], ms(1 << 20), "an hour's ceiling: {long:?}");

    let short_dir = TempDir::new("backoff-short");
    let options = |ceiling| StoreOptions {
        quiet: ceiling,
        ceiling,
        ..manual()
    };
    let (short, _) = Store::<Prefs>::open(short_dir.path(), options(ms(200))).expect("open");
    assert_eq!(
        backoffs(&short, 10),
        [1, 2, 4, 8, 16, 32, 64, 128, 200, 200].map(ms),
        "a 200 ms ceiling, after another store's long backoff"
    );
    // A save, by this thread or by the save thread once the ceiling
    // passes, gets the value and starts it over.
    short.set(prefs("dusk", 2));
    let _ = short.flush(WALL);
    assert_eq!(backoffs(&short, 2), [ms(1), ms(2)], "not started over");

    let zero_dir = TempDir::new("backoff-zero");
    let (zero, _) =
        Store::<Prefs>::open(zero_dir.path(), options(std::time::Duration::ZERO)).expect("open");
    assert_eq!(
        backoffs(&zero, 9),
        [1, 2, 4, 8, 16, 32, 64, 64, 64].map(ms),
        "a 0 ceiling backs off to 64 ms"
    );
}

static CLOSE_GATE: Gate = Gate::new();

/// An open that stops waiting for a closing store's final save takes its
/// file back before the pass decides: the save that fails then is kept for
/// a later try, never given up for an open that is gone.
#[test]
fn an_open_that_stops_waiting_keeps_the_change() {
    let dir = TempDir::new("open-gone");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 13));
    let faults = Faults::new(dir.path());
    faults.always(Op::WriteNew, Fault::Error(ENOSPC));
    store.set(prefs("dusk", 17));
    drop(store);
    // The drop's own pass has tried the save, and failed.
    assert!(saver::flush(WALL, false).is_some());
    faults.once(Op::LockId, 0, Fault::Hold(&CLOSE_GATE));
    let opens = CLOSE_GATE.opened_on_drop();
    let file = shim::canonical(dir.path()).join("prefs.json");
    let wanted = saver::ask_close(&file).expect("the store is not closing");
    assert!(CLOSE_GATE.arrived(NO_HURRY), "no pass tried the final save");
    // The open stops waiting while that pass saves.
    assert!(
        saver::withdraw(&file, wanted),
        "a pass took the file up before its save"
    );
    drop(opens);
    assert!(saver::flush(WALL, false).is_some());
    assert_eq!(
        saver::lost(&file),
        None,
        "the change was given up for an open that stopped waiting"
    );
    faults.clear();
    assert!(saver::flush(WALL, false).is_some());
    assert_eq!(
        super::saved_size(&dir),
        Some(17),
        "the kept change was not saved"
    );
}

/// A stored value whose `Drop` panics once its fuse is lit.
#[derive(Default, Serialize, Deserialize)]
struct Bomb {
    size: u32,
    #[serde(skip)]
    fuse: bool,
}

impl Persisted for Bomb {
    const NAME: &'static str = "bomb";
    const VERSION: u32 = 1;
}

impl Drop for Bomb {
    fn drop(&mut self) {
        assert!(!self.fuse, "a value whose Drop panics");
    }
}

/// The app's `Drop` code that runs on the save thread (a closed store's
/// last handle freed there, its value with it) is guarded: a panic in it
/// does not end the thread, and every other store still saves.
#[cfg(panic = "unwind")]
#[test]
fn a_panicking_drop_on_the_save_thread_spares_it() {
    let dir = TempDir::new("drop-panics");
    let (store, _) = open::<Bomb>(&dir);
    store.set(Bomb {
        size: 3,
        fuse: true,
    });
    drop(store);
    assert!(saver::flush(WALL, false).is_some(), "the thread ended");
    let other = TempDir::new("drop-panics-other");
    let (store, _) = open::<Prefs>(&other);
    store.set(prefs("dark", 12));
    assert_eq!(store.flush(WALL), Flushed::Saved, "the thread ended");
}
