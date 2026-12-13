//! One writer per folder: the lock, its errors, and one name per folder.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::os::unix::fs::MetadataExt;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Barrier, mpsc};
use std::thread;
use std::time::Duration;

use super::{Layout, Prefs, TempDir, bytes, open, plant, prefs, save, wrote};
use crate::fs::Op;
use crate::registry::{Lock, lock_outcome};
use crate::shim::{CrashPoint, Fault, Faults, Gate, Recorder};
use crate::{Access, Flushed, OpenError, Opened, ReadOnly, SaveError, Store, StoreOptions, Why};

/// Holds the folder's lock the way another process would: its own open
/// file description, locked (flock locks belong to the description, so a
/// second description in this process is refused as another process is).
pub(super) fn hold_lock(dir: &TempDir) -> File {
    fs::create_dir_all(dir.path()).expect("make the folder");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.file(".kui-persist.lock"))
        .expect("open the lock file");
    file.try_lock().expect("take the lock");
    file
}

/// A writer keeps the folder's lock for as long as the process runs: a
/// second open file description of the lock file, as another instance
/// would make, is refused while the store lives, after it saves, and after
/// it drops. A writer that let go of the lock file's handle would release
/// the lock and let a second instance write beside it.
#[test]
fn a_writer_keeps_the_folder_lock() {
    let dir = TempDir::new("keeps-lock");
    let (store, _) = open::<Prefs>(&dir);
    assert_eq!(store.access(), Access::Writer);
    let other = File::open(dir.file(".kui-persist.lock")).expect("open the lock file");
    let refused = |when: &str| {
        let got = other.try_lock();
        assert!(
            matches!(got, Err(TryLockError::WouldBlock)),
            "{when}: another instance took the lock: {got:?}"
        );
    };
    refused("open");
    save(&store, prefs("dark", 12));
    refused("after a save");
    drop(store);
    refused("after the last handle dropped");
}

/// With another instance holding the folder, a store loads but
/// saves nothing, says so, and renames nothing (a bad file stays for the
/// writer to handle). Its flush answers Clean until it is changed, and
/// then, for good, that its changes are not saved. The control: the same
/// open in a free folder writes.
#[test]
fn second_instance_read_only() {
    let dir = TempDir::new("second");
    let _other = hold_lock(&dir);
    plant(&dir, "layout.json", b"torn");
    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::Defaulted(Why::Missing));
    assert_eq!(store.access(), Access::ReadOnly(ReadOnly::OtherInstance));
    assert!(store.is_read_only());
    let second = std::time::Duration::from_secs(1);
    assert_eq!(store.flush(second), Flushed::Clean);
    save_refused(&store);
    assert!(!dir.file("prefs.json").exists());
    let unsaved = Flushed::Failed(SaveError::ReadOnly(ReadOnly::OtherInstance));
    assert_eq!(
        store.flush(second),
        unsaved,
        "a read-only store's change was called saved"
    );
    assert_eq!(store.flush(second), unsaved);
    let (layout, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Defaulted(Why::Corrupt));
    assert!(layout.is_read_only());
    assert_eq!(
        layout.flush(second),
        Flushed::Clean,
        "another read-only store, unchanged"
    );
    assert!(
        dir.file("layout.json").exists(),
        "a second instance renamed a file"
    );
    assert!(!dir.file("layout.json.bad").exists());

    let free = TempDir::new("second-control");
    let (store, _) = open::<Prefs>(&free);
    assert_eq!(store.access(), Access::Writer);
    save(&store, prefs("dark", 12));
    assert!(free.file("prefs.json").exists());
}

fn save_refused(store: &Store<Prefs>) {
    store.set(prefs("dark", 12));
    assert!(!wrote(store), "a read-only store wrote");
}

/// A lock that fails for another reason than another instance (a
/// folder where the lock file cannot be made, standing in for a volume
/// with no file locks) leaves the store a writer, unguarded, and it says
/// so.
#[test]
fn lock_error_opens_writer() {
    let dir = TempDir::new("lock-error");
    fs::create_dir_all(dir.file(".kui-persist.lock")).expect("a folder where the lock goes");
    plant(&dir, "prefs.json.tmp", b"half");
    let (store, _) = open::<Prefs>(&dir);
    assert!(
        matches!(store.access(), Access::Unlocked(_)),
        "{:?}",
        store.access()
    );
    assert!(!store.is_read_only());
    // It writes its temporary files under its own process's names: a file
    // of the shared names may be a second unguarded writer's, mid-save, so
    // it is left alone, open and save alike.
    let recorder = Recorder::new(dir.path());
    save(&store, prefs("dark", 12));
    save(&store, prefs("dark", 13));
    let pid = std::process::id();
    let calls: Vec<String> = recorder.take().iter().map(|call| call.brief()).collect();
    assert!(
        calls.contains(&format!("WriteNew prefs.json.{pid}.tmp")),
        "{calls:?}"
    );
    assert!(
        calls.contains(&format!("Link prefs.json -> prefs.json.bak.{pid}.tmp")),
        "{calls:?}"
    );
    assert_eq!(bytes(&dir, "prefs.json.tmp"), b"half");
    assert!(
        !dir.listing()
            .iter()
            .any(|name| name.contains(&pid.to_string())),
        "{:?}",
        dir.listing()
    );
}

/// How a `try_lock` answer is read: "would block" is another instance; any
/// other error (a volume with no file locks: `ENOLCK`, `ENOTSUP`) leaves
/// the folder written unguarded.
#[test]
fn lock_answers_by_kind() {
    #[cfg(target_vendor = "apple")]
    const ENOLCK: i32 = 77;
    #[cfg(not(target_vendor = "apple"))]
    const ENOLCK: i32 = 37;
    assert_eq!(lock_outcome(Ok(())), Lock::Held);
    assert_eq!(lock_outcome(Err(TryLockError::WouldBlock)), Lock::Taken);
    for code in [ENOLCK, 45] {
        let error = std::io::Error::from_raw_os_error(code);
        let kind = error.kind();
        assert_eq!(
            lock_outcome(Err(TryLockError::Error(error))),
            Lock::Failed(kind),
            "errno {code}"
        );
    }
}

/// A lock file removed while a writer runs is made and locked again at its
/// next save, so the folder stays guarded. One a second instance made and
/// holds stops every save in the folder for the rest of the run
/// ([`SaveError::LockLost`]): the store that found it, and another whose
/// value equals its file's, touch no file; a store opened there then is
/// read-only; and after that instance lets go, nothing is written still
/// (it may have written the folder's files meanwhile), and a flush says so.
#[test]
fn a_replaced_lock_file_is_locked_again() {
    let _spawns = super::no_spawns();
    let dir = TempDir::new("relock");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    let (layout, _) = open::<Layout>(&dir);
    let sized = Layout {
        font_size: 13,
        columns: vec![120],
    };
    save(&layout, sized.clone());
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    save(&store, prefs("dark", 13));
    let other = File::open(dir.file(".kui-persist.lock")).expect("the lock file made again");
    assert!(
        matches!(other.try_lock(), Err(TryLockError::WouldBlock)),
        "the new lock file was not locked"
    );
    drop(other);

    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    let held = hold_lock(&dir);
    let before = bytes(&dir, "prefs.json");
    store.set(prefs("dusk", 17));
    assert!(store.save_now().is_err(), "saved beside another instance");
    assert_eq!(store.last_error(), Some(SaveError::LockLost));
    assert_eq!(bytes(&dir, "prefs.json"), before);
    // Equal to its file, so a save would write nothing: still refused, not
    // called saved.
    layout.set(sized);
    assert!(
        layout.save_now().is_err(),
        "a store saved after the lock was lost"
    );
    assert_eq!(layout.last_error(), Some(SaveError::LockLost));
    let (later, _) = open::<super::NotClone>(&dir);
    assert_eq!(later.access(), Access::ReadOnly(ReadOnly::OtherInstance));
    drop(later);
    drop(held);
    store.set(prefs("dusk", 18));
    assert!(
        store.save_now().is_err(),
        "saved once the other instance let go"
    );
    assert_eq!(store.last_error(), Some(SaveError::LockLost));
    // The flush needs a pass of the save thread every lib test shares.
    assert_eq!(
        store.flush(std::time::Duration::from_secs(10)),
        Flushed::Failed(SaveError::LockLost)
    );
    assert_eq!(bytes(&dir, "prefs.json"), before);
}

/// Another instance's save, as it makes one: a complete file renamed over
/// the store's (a new inode, length and time).
fn write_as_another_instance(dir: &TempDir, name: &str, text: &[u8]) {
    let tmp = dir.file(&format!("{name}.other"));
    fs::write(&tmp, text).expect("write as the other instance");
    fs::rename(&tmp, dir.file(name)).expect("rename as the other instance");
}

/// A lock file replaced while a writer runs, which another instance took,
/// wrote a file of the folder under, and let go: at the next save the
/// writer can lock it again, but the folder is lost all the same
/// ([`SaveError::LockLost`]). The changed file is another store's, one that
/// only loaded its file, so the compare covers every store open in the
/// folder and what each last read; nothing is written over the other
/// instance's file or beside it, and a store opened there then is
/// read-only.
#[test]
fn a_replaced_lock_file_another_instance_wrote_under_is_lost() {
    let _spawns = super::no_spawns();
    let dir = TempDir::new("relock-written");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    {
        let (layout, _) = open::<Layout>(&dir);
        save(
            &layout,
            Layout {
                font_size: 13,
                columns: vec![120],
            },
        );
    }
    let (layout, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Loaded);
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    let held = hold_lock(&dir);
    write_as_another_instance(&dir, "layout.json", b"the other instance's");
    drop(held);
    let before = bytes(&dir, "prefs.json");

    store.set(prefs("dusk", 17));
    assert!(store.save_now().is_err(), "wrote over the other instance");
    assert_eq!(store.last_error(), Some(SaveError::LockLost));
    assert_eq!(bytes(&dir, "prefs.json"), before);
    layout.set(Layout {
        font_size: 14,
        columns: vec![80],
    });
    assert!(layout.save_now().is_err(), "a store saved in a lost folder");
    assert_eq!(bytes(&dir, "layout.json"), b"the other instance's");
    let (later, _) = open::<super::NotClone>(&dir);
    assert_eq!(later.access(), Access::ReadOnly(ReadOnly::OtherInstance));
    // The lock taken to compare was let go: the next instance can write.
    let next = File::open(dir.file(".kui-persist.lock")).expect("the lock file");
    next.try_lock().expect("the lock let go");
}

/// A lock file replaced while a writer runs, which another instance took
/// and let go without writing: the writer locks it again at its next save
/// and keeps writing, its earlier saves' files (not the load's) being the
/// ones it compares with.
#[test]
fn a_replaced_lock_file_nobody_wrote_under_stays_the_writers() {
    let _spawns = super::no_spawns();
    let dir = TempDir::new("relock-clean");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    save(&store, prefs("dark", 13));
    let (layout, _) = open::<Layout>(&dir);
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    drop(hold_lock(&dir));

    save(&store, prefs("dusk", 17));
    assert_eq!(store.last_error(), None);
    let saved: serde_json::Value =
        serde_json::from_slice(&bytes(&dir, "prefs.json")).expect("JSON");
    assert_eq!(saved["data"]["font_size"], 17);
    save(
        &layout,
        Layout {
            font_size: 14,
            columns: vec![80],
        },
    );
    let other = File::open(dir.file(".kui-persist.lock")).expect("the lock file");
    assert!(
        matches!(other.try_lock(), Err(TryLockError::WouldBlock)),
        "the lock file was not locked again"
    );
}

/// A file another instance made where a store had none, under a replaced
/// lock, is a change: the folder is lost.
#[test]
fn a_file_made_under_a_replaced_lock_loses_the_folder() {
    let _spawns = super::no_spawns();
    let dir = TempDir::new("relock-made");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    let (_layout, _) = open::<Layout>(&dir);
    assert!(!dir.file("layout.json").exists());
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    let held = hold_lock(&dir);
    write_as_another_instance(&dir, "layout.json", b"the other instance's");
    drop(held);
    store.set(prefs("dusk", 17));
    assert!(
        store.save_now().is_err(),
        "saved beside a file another made"
    );
    assert_eq!(store.last_error(), Some(SaveError::LockLost));
}

/// A store's file another instance removed under a replaced lock is a
/// change: the folder is lost.
#[test]
fn a_file_removed_under_a_replaced_lock_loses_the_folder() {
    let _spawns = super::no_spawns();
    let dir = TempDir::new("relock-removed");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    let (layout, _) = open::<Layout>(&dir);
    save(
        &layout,
        Layout {
            font_size: 13,
            columns: vec![120],
        },
    );
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    let held = hold_lock(&dir);
    fs::remove_file(dir.file("layout.json")).expect("remove as the other instance");
    drop(held);
    store.set(prefs("dusk", 17));
    assert!(
        store.save_now().is_err(),
        "saved after another removed a file"
    );
    assert_eq!(store.last_error(), Some(SaveError::LockLost));
}

/// An open that finds the lock file replaced compares too: opened after
/// another instance wrote under a replaced lock, it is read-only, and the
/// folder is lost for the stores open before it.
#[test]
fn an_open_compares_a_replaced_lock_file_too() {
    let _spawns = super::no_spawns();
    let dir = TempDir::new("relock-open");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    let (layout, _) = open::<Layout>(&dir);
    save(
        &layout,
        Layout {
            font_size: 13,
            columns: vec![120],
        },
    );
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    let held = hold_lock(&dir);
    write_as_another_instance(&dir, "layout.json", b"the other instance's");
    drop(held);
    let (later, _) = open::<super::NotClone>(&dir);
    assert_eq!(later.access(), Access::ReadOnly(ReadOnly::OtherInstance));
    store.set(prefs("dusk", 17));
    assert!(store.save_now().is_err(), "saved in a folder an open lost");
    assert_eq!(store.last_error(), Some(SaveError::LockLost));
}

/// A save that fails before its file replaces the store's takes up no file
/// it did not write: a file another instance wrote meanwhile (planted here
/// before the save, as a race would leave it) is still counted changed when
/// a replaced lock file is taken again.
#[test]
fn a_failed_save_takes_up_no_file_it_did_not_write() {
    let dir = TempDir::new("relock-failed");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    write_as_another_instance(&dir, "prefs.json", b"the other instance's");
    let faults = Faults::new(dir.path());
    // The second rename: the new file over the store's.
    faults.once(Op::Rename, 1, Fault::Error(5));
    store.set(prefs("dusk", 17));
    assert!(store.save_now().is_err(), "the save did not fail");
    faults.clear();
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    store.set(prefs("dusk", 18));
    assert!(store.save_now().is_err(), "wrote over the other instance");
    assert_eq!(store.last_error(), Some(SaveError::LockLost));
    assert_eq!(bytes(&dir, "prefs.json"), b"the other instance's");
}

static OPEN_GATE: Gate = Gate::new();

/// A store whose open is under way (registered, still loading) when another
/// store's save locks a replaced lock file again is left out of the
/// compare: it has recorded nothing yet. Both stay writers.
#[test]
fn an_open_under_way_is_left_out_of_a_relock() {
    let dir = TempDir::new("relock-opening");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    {
        let (layout, _) = open::<Layout>(&dir);
        save(
            &layout,
            Layout {
                font_size: 13,
                columns: vec![120],
            },
        );
    }
    let faults = Faults::new(dir.path());
    // Held at its load's read of the file.
    faults.once(Op::Read, 0, Fault::Hold(&OPEN_GATE));
    let opens = OPEN_GATE.opened_on_drop();
    let path = dir.path().to_path_buf();
    let opening = thread::spawn(move || {
        Store::<Layout>::open(&path, super::manual()).expect("open the store")
    });
    assert!(
        OPEN_GATE.arrived(std::time::Duration::from_secs(10)),
        "the open never read its file"
    );
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    save(&store, prefs("dusk", 17));
    drop(opens);
    let (layout, opened) = opening.join().expect("the open");
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(layout.access(), Access::Writer);
    save(
        &layout,
        Layout {
            font_size: 14,
            columns: vec![80],
        },
    );
}

/// A layout file as another instance would write it: `font_size`, saved
/// by a store in a folder of its own.
fn layout_file(font_size: u32) -> Vec<u8> {
    let dir = TempDir::new(&format!("layout-file-{font_size}"));
    let (layout, _) = open::<Layout>(&dir);
    save(
        &layout,
        Layout {
            font_size,
            columns: vec![120],
        },
    );
    bytes(&dir, "layout.json")
}

static LOAD_GATE: Gate = Gate::new();

/// A file another instance writes while an open loads it is loaded again,
/// so the store's value and its record are the file the value came from.
/// Here the open has read the old file and waits; another instance takes a
/// replaced lock, writes, and lets go; this process's relock leaves the
/// opening store out (it is busy) and keeps the folder. The store then
/// holds the other instance's value, and saves over a file it has read.
#[test]
fn a_file_written_while_an_open_loads_it_is_loaded_again() {
    let _spawns = super::no_spawns();
    let dir = TempDir::new("relock-loading");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    {
        let (layout, _) = open::<Layout>(&dir);
        save(
            &layout,
            Layout {
                font_size: 13,
                columns: vec![120],
            },
        );
    }
    let theirs = layout_file(97);
    let faults = Faults::new(dir.path());
    // The open's read of the file's identity once its load has ended.
    faults.once(Op::DataId, 0, Fault::Hold(&LOAD_GATE));
    let opens = LOAD_GATE.opened_on_drop();
    let path = dir.path().to_path_buf();
    let opening = thread::spawn(move || {
        Store::<Layout>::open(&path, super::manual()).expect("open the store")
    });
    assert!(
        LOAD_GATE.arrived(Duration::from_secs(10)),
        "the open never ended its load"
    );
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    let held = hold_lock(&dir);
    write_as_another_instance(&dir, "layout.json", &theirs);
    drop(held);
    save(&store, prefs("dusk", 17));
    drop(opens);
    let (layout, opened) = opening.join().expect("the open");
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(layout.access(), Access::Writer);
    assert_eq!(
        layout.read(|value| value.font_size),
        97,
        "the store kept a value older than its file"
    );
    save(
        &layout,
        Layout {
            font_size: 14,
            columns: vec![80],
        },
    );
}

static CHANGING_GATES: [Gate; 3] = [Gate::new(), Gate::new(), Gate::new()];

/// A file another process keeps writing while an open loads it (each of
/// the open's loads) opens the store read-only: its value may be older than
/// the file, so it never saves over it. The folder's other stores go on
/// until the lock file is next found replaced: the store's record is then
/// unknown, which the relock counts changed.
#[test]
fn a_file_that_keeps_changing_while_an_open_loads_it_opens_read_only() {
    let dir = TempDir::new("relock-changing");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    {
        let (layout, _) = open::<Layout>(&dir);
        save(
            &layout,
            Layout {
                font_size: 13,
                columns: vec![120],
            },
        );
    }
    let files: Vec<Vec<u8>> = (0..3).map(|n| layout_file(90 + n)).collect();
    let faults = Faults::new(dir.path());
    for (n, gate) in CHANGING_GATES.iter().enumerate() {
        faults.once(Op::DataId, n, Fault::Hold(gate));
    }
    let opens: Vec<_> = CHANGING_GATES.iter().map(Gate::opened_on_drop).collect();
    let path = dir.path().to_path_buf();
    let opening = thread::spawn(move || {
        Store::<Layout>::open(&path, super::manual()).expect("open the store")
    });
    for ((gate, file), open) in CHANGING_GATES.iter().zip(&files).zip(opens) {
        assert!(
            gate.arrived(Duration::from_secs(10)),
            "the open did not load again"
        );
        write_as_another_instance(&dir, "layout.json", file);
        drop(open);
    }
    let (layout, opened) = opening.join().expect("the open");
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(layout.access(), Access::ReadOnly(ReadOnly::OtherInstance));
    layout.set(Layout {
        font_size: 14,
        columns: vec![80],
    });
    assert!(!wrote(&layout), "saved over a file it may not have read");
    assert_eq!(bytes(&dir, "layout.json"), files[2]);
    save(&store, prefs("dusk", 17));
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    store.set(prefs("dusk", 18));
    assert!(
        store.save_now().is_err(),
        "an unknown record counted unchanged"
    );
    assert_eq!(store.last_error(), Some(SaveError::LockLost));
}

/// A store's file whose identity cannot be read after a load is loaded
/// again (which file the load read is not known); once read, the record is
/// known, and a relock where nobody wrote keeps the folder.
#[test]
fn an_unreadable_identity_after_a_load_loads_again() {
    let dir = TempDir::new("relock-unread-load");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    {
        let (layout, _) = open::<Layout>(&dir);
        save(
            &layout,
            Layout {
                font_size: 13,
                columns: vec![120],
            },
        );
    }
    let faults = Faults::new(dir.path());
    faults.once(Op::DataId, 0, Fault::Error(5));
    let (layout, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(layout.access(), Access::Writer);
    faults.clear();
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    save(&store, prefs("dusk", 17));
    assert_eq!(store.last_error(), None);
}

/// A store's file whose identity stays unreadable after each of the open's
/// loads opens the store read-only: which file it read is never known.
#[test]
fn an_identity_that_stays_unreadable_after_the_loads_opens_read_only() {
    let dir = TempDir::new("relock-never-read");
    {
        let (layout, _) = open::<Layout>(&dir);
        save(
            &layout,
            Layout {
                font_size: 13,
                columns: vec![120],
            },
        );
    }
    let faults = Faults::new(dir.path());
    faults.always(Op::DataId, Fault::Error(5));
    let (layout, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(layout.access(), Access::ReadOnly(ReadOnly::OtherInstance));
    assert_eq!(layout.read(|value| value.font_size), 13);
}

static ASIDE_GATE: Gate = Gate::new();

/// A bad file an open sets aside is renamed by name: if another process
/// wrote the file between the load's read and that rename, what went aside
/// is the other process's file, unread, and the store opens read-only.
#[test]
fn a_file_set_aside_unread_opens_read_only() {
    let dir = TempDir::new("relock-set-aside");
    let theirs = layout_file(97);
    plant(&dir, "layout.json", b"not json");
    let faults = Faults::new(dir.path());
    // The load's rename of the bad file aside.
    faults.once(Op::Rename, 0, Fault::Hold(&ASIDE_GATE));
    let opens = ASIDE_GATE.opened_on_drop();
    let path = dir.path().to_path_buf();
    let opening = thread::spawn(move || {
        Store::<Layout>::open(&path, super::manual()).expect("open the store")
    });
    assert!(
        ASIDE_GATE.arrived(Duration::from_secs(10)),
        "the open never set its bad file aside"
    );
    write_as_another_instance(&dir, "layout.json", &theirs);
    drop(opens);
    let (layout, _) = opening.join().expect("the open");
    assert_eq!(layout.access(), Access::ReadOnly(ReadOnly::OtherInstance));
    assert_eq!(bytes(&dir, "layout.json.bad"), theirs);
}

static SAVE_GATE: Gate = Gate::new();

/// A store's own save under way when another store's save locks a replaced
/// lock file again is left out of the compare: the file it is replacing is
/// its own, not another instance's. Both saves write, and the folder stays
/// the writer's.
#[test]
fn a_save_under_way_is_left_out_of_a_relock() {
    let dir = TempDir::new("relock-saving");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    let (layout, _) = open::<Layout>(&dir);
    let faults = Faults::new(dir.path());
    // Held once its file has replaced the store's, before it records it.
    faults.once(Op::SyncFolder, 0, Fault::Hold(&SAVE_GATE));
    let opens = SAVE_GATE.opened_on_drop();
    store.set(prefs("dusk", 17));
    let saving = store.clone();
    let first = thread::spawn(move || saving.save_now().map_err(|e| e.kind()));
    assert!(
        SAVE_GATE.arrived(std::time::Duration::from_secs(10)),
        "the save never reached its folder sync"
    );
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    layout.set(Layout {
        font_size: 14,
        columns: vec![80],
    });
    let second = layout.save_now().map_err(|e| e.kind());
    drop(opens);
    assert!(first.join().expect("the first save").is_ok());
    assert!(second.is_ok(), "lost to its own save: {second:?}");
    assert_eq!(store.last_error(), None);
    assert_eq!(layout.last_error(), None);
    let other = File::open(dir.file(".kui-persist.lock")).expect("the lock file");
    assert!(
        matches!(other.try_lock(), Err(TryLockError::WouldBlock)),
        "the lock file was not locked again"
    );
}

static READ_GATE: Gate = Gate::new();

/// A relock reads the stores' files with the registry unlocked: while its
/// read is held, an open in another folder goes on. A volume that hangs
/// then holds up only its own folder.
#[test]
fn a_relock_reads_the_stores_files_with_the_registry_unlocked() {
    let dir = TempDir::new("relock-unlocked");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    let faults = Faults::new(dir.path());
    faults.once(Op::DataId, 0, Fault::Hold(&READ_GATE));
    let opens = READ_GATE.opened_on_drop();
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    store.set(prefs("dusk", 17));
    let saving = store.clone();
    let relocking = thread::spawn(move || saving.save_now().map_err(|e| e.kind()));
    assert!(
        READ_GATE.arrived(Duration::from_secs(10)),
        "the relock never read the store's file"
    );
    let other = TempDir::new("relock-unlocked-other");
    let path = other.path().to_path_buf();
    let (sent, got) = mpsc::channel();
    thread::spawn(move || {
        let opened = Store::<Prefs>::open(&path, super::manual()).is_ok();
        let _ = sent.send(opened);
    });
    assert_eq!(
        got.recv_timeout(Duration::from_secs(5)),
        Ok(true),
        "an open in another folder waited for the relock's read"
    );
    drop(opens);
    assert!(relocking.join().expect("the save").is_ok());
    assert_eq!(store.last_error(), None);
}

static WAIT_GATE: Gate = Gate::new();

/// A save in a folder whose relock is under way, which finds the lock file
/// replaced, waits for its answer (it would otherwise take this process's
/// own fresh lock for another instance's), then saves.
#[test]
fn a_save_waits_for_a_relock_under_way() {
    let dir = TempDir::new("relock-save-waits");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    let (layout, _) = open::<Layout>(&dir);
    let faults = Faults::new(dir.path());
    faults.once(Op::DataId, 0, Fault::Hold(&WAIT_GATE));
    let opens = WAIT_GATE.opened_on_drop();
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    store.set(prefs("dusk", 17));
    let saving = store.clone();
    let relocking = thread::spawn(move || saving.save_now().map_err(|e| e.kind()));
    assert!(
        WAIT_GATE.arrived(Duration::from_secs(10)),
        "the relock never read the store's file"
    );
    layout.set(Layout {
        font_size: 14,
        columns: vec![80],
    });
    let (sent, got) = mpsc::channel();
    let second = layout.clone();
    let waiting = thread::spawn(move || {
        let saved = second.save_now().map_err(|e| e.kind());
        let _ = sent.send(());
        saved
    });
    assert!(
        got.recv_timeout(Duration::from_millis(300)).is_err(),
        "a save went on beside a relock under way"
    );
    drop(opens);
    assert!(relocking.join().expect("the save").is_ok());
    let saved = waiting.join().expect("the waiting save");
    assert!(saved.is_ok(), "the waiting save failed: {saved:?}");
    assert_eq!(layout.last_error(), None);
}

static OPEN_WAIT_GATE: Gate = Gate::new();

/// An open in a folder whose relock is under way waits for its answer even
/// when its own check of the lock file passes (here, a read that fails,
/// which tells nothing of another instance): its store is then registered
/// after the relock, never beside it unseen. It opens as the writer.
#[test]
fn an_open_waits_for_a_relock_under_way() {
    let dir = TempDir::new("relock-wait");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    let faults = Faults::new(dir.path());
    faults.once(Op::DataId, 0, Fault::Hold(&OPEN_WAIT_GATE));
    let opens = OPEN_WAIT_GATE.opened_on_drop();
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    store.set(prefs("dusk", 17));
    let saving = store.clone();
    let relocking = thread::spawn(move || saving.save_now().map_err(|e| e.kind()));
    assert!(
        OPEN_WAIT_GATE.arrived(Duration::from_secs(10)),
        "the relock never read the store's file"
    );
    faults.once(Op::LockId, 0, Fault::Error(5));
    let path = dir.path().to_path_buf();
    let (sent, got) = mpsc::channel();
    let opening = thread::spawn(move || {
        let (layout, _) = Store::<Layout>::open(&path, super::manual()).expect("open the store");
        let _ = sent.send(());
        layout
    });
    assert!(
        got.recv_timeout(Duration::from_millis(300)).is_err(),
        "an open went on beside a relock under way"
    );
    drop(opens);
    let layout = opening.join().expect("the open");
    assert_eq!(layout.access(), Access::Writer);
    assert!(relocking.join().expect("the save").is_ok());
    save(
        &layout,
        Layout {
            font_size: 14,
            columns: vec![80],
        },
    );
}

static RENAME_GATE: Gate = Gate::new();
static SECOND_READ_GATE: Gate = Gate::new();

/// A store's own save that records its file after a relock read it, and
/// before the relock compares, is left out of the compare (the relock read
/// the file before the save replaced it): both saves write, and the folder
/// stays the writer's.
#[test]
fn a_record_made_while_a_relock_reads_is_left_out() {
    let dir = TempDir::new("relock-record");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    let (layout, _) = open::<Layout>(&dir);
    save(
        &layout,
        Layout {
            font_size: 13,
            columns: vec![120],
        },
    );
    let faults = Faults::new(dir.path());
    // The store's save waits before its file replaces the store's.
    faults.once(Op::Rename, 1, Fault::Hold(&RENAME_GATE));
    let renames = RENAME_GATE.opened_on_drop();
    store.set(prefs("dusk", 17));
    let saving = store.clone();
    let first = thread::spawn(move || saving.save_now().map_err(|e| e.kind()));
    assert!(
        RENAME_GATE.arrived(Duration::from_secs(10)),
        "the save never reached its rename"
    );
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    // The relock reads the store's file, then waits at the layout's.
    faults.once(Op::DataId, 1, Fault::Hold(&SECOND_READ_GATE));
    let reads = SECOND_READ_GATE.opened_on_drop();
    layout.set(Layout {
        font_size: 14,
        columns: vec![80],
    });
    let relocking = layout.clone();
    let second = thread::spawn(move || relocking.save_now().map_err(|e| e.kind()));
    assert!(
        SECOND_READ_GATE.arrived(Duration::from_secs(10)),
        "the relock never read the second file"
    );
    drop(renames);
    assert!(first.join().expect("the first save").is_ok());
    drop(reads);
    let second = second.join().expect("the second save");
    assert!(
        second.is_ok(),
        "lost to a record made while it read: {second:?}"
    );
    assert_eq!(store.last_error(), None);
    assert_eq!(layout.last_error(), None);
    let other = File::open(dir.file(".kui-persist.lock")).expect("the lock file");
    assert!(
        matches!(other.try_lock(), Err(TryLockError::WouldBlock)),
        "the lock file was not locked again"
    );
}

static CRASH_GATE: Gate = Gate::new();

/// A relock that dies part way (a read that panics) still ends: an open
/// that was waiting for it is woken, and opens.
#[test]
fn a_relock_that_panics_wakes_its_waiters() {
    let dir = TempDir::new("relock-panic");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    let (_layout, _) = open::<Layout>(&dir);
    let faults = Faults::new(dir.path());
    // The relock waits at its first read, then dies at its second.
    faults.once(Op::DataId, 0, Fault::Hold(&CRASH_GATE));
    faults.once(Op::DataId, 1, Fault::Crash);
    let opens = CRASH_GATE.opened_on_drop();
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    store.set(prefs("dusk", 17));
    let saving = store.clone();
    let relocking = thread::spawn(move || {
        panic::catch_unwind(AssertUnwindSafe(|| saving.save_now()))
            .err()
            .map(|crash| crash.is::<CrashPoint>())
    });
    assert!(
        CRASH_GATE.arrived(Duration::from_secs(10)),
        "the relock never read the store's file"
    );
    let path = dir.path().to_path_buf();
    let (sent, got) = mpsc::channel();
    thread::spawn(move || {
        let opened = Store::<super::NotClone>::open(&path, super::manual()).is_ok();
        let _ = sent.send(opened);
    });
    assert!(
        got.recv_timeout(Duration::from_millis(300)).is_err(),
        "an open went on beside a relock under way"
    );
    drop(opens);
    assert_eq!(relocking.join().expect("the relock's thread"), Some(true));
    store.abandon();
    assert_eq!(
        got.recv_timeout(Duration::from_secs(5)),
        Ok(true),
        "an open waited for a relock that died"
    );
}

/// A store's file that cannot be read when a replaced lock file is locked
/// again tells nothing of what another instance did: the folder is lost.
#[test]
fn a_store_file_unreadable_at_a_relock_loses_the_folder() {
    let dir = TempDir::new("relock-unread");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    let faults = Faults::new(dir.path());
    faults.once(Op::DataId, 0, Fault::Error(5));
    store.set(prefs("dusk", 17));
    assert!(store.save_now().is_err(), "saved after an unread compare");
    assert_eq!(store.last_error(), Some(SaveError::LockLost));
}

/// The lock file's identity is read before each save that writes, and
/// only then: an unchanged value reads nothing.
#[test]
fn the_lock_is_checked_before_each_write() {
    let dir = TempDir::new("lock-check");
    let (store, _) = open::<Prefs>(&dir);
    let faults = Faults::new(dir.path());
    faults.once(Op::LockId, 0, Fault::Error(13));
    // An identity that cannot be read is no sign of a second instance: the
    // save goes on.
    save(&store, prefs("dark", 12));
    faults.clear();
    let recorder = Recorder::new(dir.path());
    store.set(prefs("dark", 12));
    assert!(!wrote(&store));
    assert!(recorder.take().is_empty());
}

/// The same file under a name in capitals, as a case-blind volume sees it.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Shout;

impl crate::Persisted for Shout {
    const NAME: &'static str = "PREFS";
    const VERSION: u32 = 1;
}

/// A name opens once per folder in a process, letter case aside: a second
/// open is refused while any handle to the first lives, and succeeds once
/// the last drops. The control: another name, and the same name in another
/// folder, open meanwhile.
#[test]
fn a_name_opens_once_per_folder() {
    let dir = TempDir::new("once");
    let (first, _) = open::<Prefs>(&dir);
    let handle = first.clone();
    drop(first);
    assert!(matches!(
        Store::<Prefs>::open(dir.path(), StoreOptions::default()),
        Err(OpenError::AlreadyOpen)
    ));
    assert!(matches!(
        Store::<Shout>::open(dir.path(), StoreOptions::default()),
        Err(OpenError::AlreadyOpen)
    ));
    let _layout = open::<Layout>(&dir);
    let other = TempDir::new("once-other");
    let _elsewhere = open::<Prefs>(&other);
    drop(handle);
    let (again, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::Defaulted(Why::Missing));
    assert_eq!(again.access(), Access::Writer);
}

/// The temporary folder's second canonical spelling, under the macOS
/// `/System/Volumes/Data` firmlink (`realpath` keeps both): the same
/// directory by device and inode. `None` where there is none, which on
/// macOS fails the test when the folder is on the data volume (there the
/// firmlink always gives one), so the tests below cannot skip unnoticed
/// where they are meant to run. The volume is told by its device number,
/// which the read-only system volume shares with the data volume (one
/// group): no temporary folder lives on the system volume.
fn second_spelling(dir: &TempDir) -> Option<PathBuf> {
    let data = Path::new("/System/Volumes/Data");
    fs::create_dir_all(dir.path()).expect("make the folder");
    let canonical = fs::canonicalize(dir.path()).expect("the canonical folder");
    let other = data.join(canonical.strip_prefix("/").expect("an absolute folder"));
    let id = |path: &Path| fs::metadata(path).ok().map(|m| (m.dev(), m.ino()));
    let distinct = fs::canonicalize(&other).is_ok_and(|c| c != canonical);
    if distinct && id(&canonical).is_some() && id(&canonical) == id(&other) {
        return Some(other);
    }
    let on_data = !canonical.starts_with(data)
        && id(&canonical).map(|(dev, _)| dev) == id(data).map(|(dev, _)| dev);
    assert!(
        !(cfg!(target_os = "macos") && on_data),
        "no second spelling of {} on the data volume",
        canonical.display()
    );
    eprintln!("{}: no second spelling here; skipped", canonical.display());
    None
}

/// One folder reached by two canonical spellings is one folder: one lock
/// and one set of names, so neither spelling's store is taken for another
/// instance's. A store opened under the second spelling uses the
/// registry's: its lock check finds the folder (a removed lock file is
/// locked again), and its name is freed when it drops. Skipped where the
/// temporary folder has no second spelling.
#[test]
fn a_folder_under_another_spelling_is_one_folder() {
    let dir = TempDir::new("spelling");
    let (first, _) = open::<Prefs>(&dir);
    let Some(other) = second_spelling(&dir) else {
        return;
    };
    let again = Store::<Prefs>::open(&other, StoreOptions::default());
    assert!(
        matches!(again, Err(OpenError::AlreadyOpen)),
        "the name opened twice in one folder"
    );
    let (layout, _) = Store::<Layout>::open(&other, StoreOptions::default()).expect("open");
    assert_eq!(layout.access(), Access::Writer);
    assert_eq!(first.access(), Access::Writer);
    save(
        &layout,
        Layout {
            font_size: 15,
            columns: vec![1],
        },
    );
    assert!(dir.file("layout.json").exists());

    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    save(
        &layout,
        Layout {
            font_size: 16,
            columns: vec![1],
        },
    );
    let lock = File::open(dir.file(".kui-persist.lock")).expect("the lock file made again");
    assert!(
        matches!(lock.try_lock(), Err(TryLockError::WouldBlock)),
        "the new lock file was not locked"
    );
    drop(lock);

    drop(layout);
    let (again, opened) = Store::<Layout>::open(dir.path(), StoreOptions::default())
        .expect("the name freed under the other spelling");
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(again.access(), Access::Writer);
}

/// A store dropped while its final save fails, opened again under the
/// folder's second spelling: the open waits for that save under the
/// registry's spelling, which gives the change up, and then opens with the
/// last good file. Skipped where the temporary folder has no second
/// spelling.
#[test]
fn a_reopen_under_another_spelling_waits_for_the_final_save() {
    const ENOSPC: i32 = 28;
    let dir = TempDir::new("spelling-reopen");
    let (store, _) = open::<Prefs>(&dir);
    let Some(other) = second_spelling(&dir) else {
        return;
    };
    save(&store, prefs("dark", 13));
    let faults = Faults::new(dir.path());
    faults.always(Op::WriteNew, Fault::Error(ENOSPC));
    store.set(prefs("dusk", 17));
    drop(store);
    let reopened = Store::<Prefs>::open(&other, StoreOptions::default());
    faults.clear();
    let (store, _) = reopened.expect("the name freed once its final save was given up");
    assert_eq!(store.read(Clone::clone), prefs("dark", 13));
    assert_eq!(store.access(), Access::Writer);
}

/// Two threads opening one new folder at once, each under its own
/// spelling, share one entry: an open that read identities with the
/// registry unlocked compares the entry the other pushed meanwhile. Both
/// stores write; two entries would make the later one another instance's
/// (read-only). Many folders, so the two opens overlap in most of them.
/// Skipped where the temporary folder has no second spelling.
#[test]
fn opens_racing_under_two_spellings_share_one_folder() {
    let dirs: Vec<TempDir> = (0..48)
        .map(|i| TempDir::new(&format!("race-{i}")))
        .collect();
    let mut spellings = Vec::new();
    for dir in &dirs {
        let Some(other) = second_spelling(dir) else {
            return;
        };
        let canonical = fs::canonicalize(dir.path()).expect("the canonical folder");
        spellings.push((canonical, other));
    }
    for (canonical, other) in &spellings {
        let start = Barrier::new(2);
        let (first, second) = thread::scope(|scope| {
            let first = scope.spawn(|| {
                start.wait();
                let (store, _) = Store::<Prefs>::open(canonical, StoreOptions::default())
                    .expect("open under the first spelling");
                store.access()
            });
            let second = scope.spawn(|| {
                start.wait();
                let (store, _) = Store::<Layout>::open(other, StoreOptions::default())
                    .expect("open under the second spelling");
                store.access()
            });
            (
                first.join().expect("the first open"),
                second.join().expect("the second open"),
            )
        });
        assert_eq!(
            (first, second),
            (Access::Writer, Access::Writer),
            "{}",
            other.display()
        );
    }
}
