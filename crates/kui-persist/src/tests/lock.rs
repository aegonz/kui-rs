//! One writer per folder: the lock, its errors, and one name per folder.

use std::fs::{self, File, OpenOptions, TryLockError};

use super::{Layout, Prefs, TempDir, open, plant, prefs, save, wrote};
use crate::{Access, OpenError, Opened, ReadOnly, Store, StoreOptions, Why};

/// Holds the folder's lock the way another process would: its own open
/// file description, locked (flock locks belong to the description, so a
/// second description in this process is refused as another process is).
fn hold_lock(dir: &TempDir) -> File {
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
/// writer to handle). The control: the same open in a free folder writes.
#[test]
fn second_instance_read_only() {
    let dir = TempDir::new("second");
    let _other = hold_lock(&dir);
    plant(&dir, "layout.json", b"torn");
    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::Defaulted(Why::Missing));
    assert_eq!(store.access(), Access::ReadOnly(ReadOnly::OtherInstance));
    assert!(store.is_read_only());
    save_refused(&store);
    assert!(!dir.file("prefs.json").exists());
    let (layout, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Defaulted(Why::Corrupt));
    assert!(layout.is_read_only());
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
    // It writes, so it tidies what a killed run left, as a writer does.
    assert!(!dir.file("prefs.json.tmp").exists());
    save(&store, prefs("dark", 12));
    assert!(dir.file("prefs.json").exists());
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
