//! What a store does when the system refuses it a file or a folder.

use std::fs;
use std::os::unix::fs::PermissionsExt;

use serde_json::json;

use super::{Layout, Prefs, TempDir, bytes, envelope_bytes, open, plant, prefs, save, wrote};
use crate::store::Saved;
use crate::{OpenError, Opened};

/// The probe the tests below skip on says modes are enforced for any user
/// but root (a file this process makes is owned by its effective user), so
/// those tests run, and it leaves the folder empty. Root may or may not be
/// held to modes, so its answer is not checked.
#[test]
fn the_mode_probe_runs_the_tests_unless_root() {
    use std::os::unix::fs::MetadataExt;
    let dir = TempDir::new("mode-probe");
    let enforced = dir.modes_enforced("the_mode_probe_runs_the_tests_unless_root");
    let owner = fs::metadata(dir.path()).expect("the folder").uid();
    if owner != 0 {
        assert!(enforced, "the probe skips the tests for uid {owner}");
    }
    assert!(dir.listing().is_empty(), "the probe left a file");
}

/// A file that exists but cannot be read (no permission, or a folder in
/// its place) fails the open and is left as it is: it may be good, so it is
/// neither moved aside nor defaulted over. The name is free again after.
#[test]
fn an_unreadable_file_fails_the_open_and_is_left() {
    let dir = TempDir::new("unreadable");
    if !dir.modes_enforced("an_unreadable_file_fails_the_open_and_is_left") {
        return;
    }
    let good = envelope_bytes(
        "prefs",
        1,
        &serde_json::to_value(prefs("dark", 9)).expect("value"),
    );
    plant(&dir, ".kui-persist.lock", b"");
    plant(&dir, "prefs.json", &good);
    fs::set_permissions(dir.file("prefs.json"), fs::Permissions::from_mode(0o000)).expect("chmod");
    let before = dir.listing();
    let refused = crate::Store::<Prefs>::open(dir.path(), crate::StoreOptions::default());
    assert!(
        matches!(refused, Err(OpenError::Read { .. })),
        "{refused:?}"
    );
    assert_eq!(dir.listing(), before);
    fs::set_permissions(dir.file("prefs.json"), fs::Permissions::from_mode(0o600)).expect("chmod");
    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(store.read(|p| p.font_size), 9);
    drop(store);

    fs::remove_file(dir.file("prefs.json")).expect("remove");
    fs::create_dir(dir.file("prefs.json")).expect("a folder in its place");
    let refused = crate::Store::<Prefs>::open(dir.path(), crate::StoreOptions::default());
    assert!(
        matches!(refused, Err(OpenError::Read { .. })),
        "{refused:?}"
    );
}

/// Once the new file has replaced the old, a folder sync that fails (a
/// folder this process may write but not list) still counts as a save: the
/// value is clean, and saving again does not make the new file the `.bak`.
#[test]
fn a_folder_sync_failure_after_the_rename_is_still_a_save() {
    let dir = TempDir::new("sync-after-rename");
    if !dir.modes_enforced("a_folder_sync_failure_after_the_rename_is_still_a_save") {
        return;
    }
    let (a, b) = (prefs("light", 11), prefs("dark", 13));
    let (store, _) = open::<Prefs>(&dir);
    save(&store, a.clone());
    let first = bytes(&dir, "prefs.json");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o300)).expect("chmod");
    store.set(b.clone());
    let saved = store.save_now();
    let again = store.save_now();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
    assert!(matches!(saved, Ok(Saved::FolderNotSynced(_))), "{saved:?}");
    assert!(matches!(again, Ok(Saved::Nothing)), "{again:?}");
    assert_eq!(bytes(&dir, "prefs.json.bak"), first);
    assert_eq!(store.last_error(), None, "a made save reported as failed");
    // The folder's sync is owed to the next flush, which makes it.
    assert_eq!(
        store.flush(std::time::Duration::from_secs(10)),
        crate::Flushed::Saved
    );
    assert_eq!(
        store.flush(std::time::Duration::from_secs(1)),
        crate::Flushed::Clean
    );
    drop(store);
    assert_eq!(open::<Prefs>(&dir).0.read(Clone::clone), b);
}

/// A migrated original that cannot be kept aside (the folder refuses new
/// names) fails the save and stays owed, so the original is never replaced
/// unkept; the next save that can, keeps it. (The seam's test of the same
/// name fails the aside alone.)
#[test]
fn a_failed_aside_stays_owed() {
    let dir = TempDir::new("aside-owed");
    if !dir.modes_enforced("a_failed_aside_stays_owed") {
        return;
    }
    let original = envelope_bytes("layout", 1, &json!({"size": 12}));
    plant(&dir, "layout.json", &original);
    let (store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Migrated { from: 1 });
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).expect("chmod");
    store.update(|layout| layout.font_size = 13);
    let refused = store.save_now();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(bytes(&dir, "layout.json"), original);
    assert!(!dir.file("layout.v1.json").exists());
    assert!(wrote(&store));
    assert_eq!(bytes(&dir, "layout.v1.json"), original);
}

/// A lock file this user may read but not write still locks the folder (a
/// file lock needs no write access): the store is the writer, and a second
/// open file description is refused. Skipped where modes are not enforced.
#[test]
fn a_read_only_lock_file_still_locks() {
    let dir = TempDir::new("lock-read-only");
    plant(&dir, ".kui-persist.lock", b"");
    let lock = dir.file(".kui-persist.lock");
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o400)).expect("chmod");
    if fs::OpenOptions::new().write(true).open(&lock).is_ok() {
        return;
    }
    let (store, _) = open::<Prefs>(&dir);
    assert_eq!(store.access(), crate::Access::Writer);
    let other = fs::File::open(&lock).expect("open the lock file");
    assert!(
        matches!(other.try_lock(), Err(fs::TryLockError::WouldBlock)),
        "the read-only lock file was not locked"
    );
}
