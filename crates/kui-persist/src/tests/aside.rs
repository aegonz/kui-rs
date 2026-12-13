//! Setting a store's files aside, or discarding them, while it is open
//! ([`Store::set_aside`], [`Store::discard`]): one open, and the store goes
//! on as if it had opened on no file.

use std::fs;

use super::lock::hold_lock;
use super::{Prefs, TempDir, bytes, envelope_of, open, plant, prefs, save, wrote};
use crate::{Access, AsideError, ReadOnly, SaveError};

/// The file and its `.bak` go to `.bad` and `.bak.bad`, the value starts
/// over from the default, and the next save writes a whole new file with
/// no `.bak`, even for a value equal to the one set aside: the store does
/// not compare with a file that is no longer there.
#[test]
fn a_set_aside_file_is_written_again_even_when_equal() {
    let dir = TempDir::new("aside");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    save(&store, prefs("dark", 13));
    let main = bytes(&dir, "prefs.json");
    let bak = bytes(&dir, "prefs.json.bak");

    store.set_aside().expect("set aside");
    assert_eq!(bytes(&dir, "prefs.json.bad"), main);
    assert_eq!(bytes(&dir, "prefs.json.bak.bad"), bak);
    assert!(!dir.file("prefs.json").exists() && !dir.file("prefs.json.bak").exists());
    assert_eq!(store.read(Clone::clone), Prefs::default());
    assert!(!wrote(&store), "nothing changed since the set-aside");

    // The value set aside, set again: saved, not skipped as equal.
    store.set(prefs("dark", 13));
    assert!(wrote(&store), "skipped as equal to a file set aside");
    assert_eq!(envelope_of(&dir, "prefs.json")["data"]["font_size"], 13);
    assert!(!dir.file("prefs.json.bak").exists(), "a .bak of nothing");
    assert_eq!(store.last_error(), None);
}

/// After a set-aside the store still holds its folder through a lock file
/// replaced and taken again (nobody wrote meanwhile): the file it set
/// aside is not read as one another instance removed.
#[test]
fn a_set_aside_store_keeps_its_folder_through_a_relock() {
    let _spawns = super::no_spawns();
    let dir = TempDir::new("aside-relock");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    store.set_aside().expect("set aside");
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    drop(hold_lock(&dir));

    store.set(prefs("dusk", 17));
    assert!(wrote(&store), "the folder read as lost");
    assert_eq!(store.last_error(), None);
    assert_eq!(envelope_of(&dir, "prefs.json")["data"]["font_size"], 17);
}

/// `discard` moves the file and its `.bak` to `.discarded` and
/// `.bak.discarded`, deleting nothing; a `.bad` set aside before stays as
/// it was. The next discard replaces them: one of each per store, however
/// many launches discard.
#[test]
fn discard_keeps_the_files_apart_and_an_older_bad() {
    let dir = TempDir::new("discard");
    plant(&dir, "prefs.json.bad", b"set aside before");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    save(&store, prefs("dark", 13));
    let main = bytes(&dir, "prefs.json");
    let bak = bytes(&dir, "prefs.json.bak");

    store.discard().expect("discard");
    assert!(!dir.file("prefs.json").exists() && !dir.file("prefs.json.bak").exists());
    assert_eq!(bytes(&dir, "prefs.json.discarded"), main);
    assert_eq!(bytes(&dir, "prefs.json.bak.discarded"), bak);
    assert_eq!(bytes(&dir, "prefs.json.bad"), b"set aside before");
    assert!(!dir.file("prefs.json.bak.bad").exists());
    assert_eq!(store.read(Clone::clone), Prefs::default());
    store.set(prefs("dark", 13));
    assert!(wrote(&store), "skipped as equal to a discarded file");

    // A second discard replaces the first's files.
    save(&store, prefs("dusk", 14));
    let main = bytes(&dir, "prefs.json");
    let bak = bytes(&dir, "prefs.json.bak");
    store.discard().expect("discard again");
    assert_eq!(bytes(&dir, "prefs.json.discarded"), main);
    assert_eq!(bytes(&dir, "prefs.json.bak.discarded"), bak);
    let discarded: Vec<String> = dir
        .listing()
        .into_iter()
        .filter(|name| name.contains("discarded"))
        .collect();
    assert_eq!(
        discarded,
        ["prefs.json.bak.discarded", "prefs.json.discarded"],
        "discards pile up"
    );
}

/// Nothing moves while a change is unsaved, nor for a store that does not
/// hold its folder; a refused rename leaves the value as it was.
#[test]
fn a_set_aside_is_refused_without_moving_anything() {
    let dir = TempDir::new("aside-refused");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    store.set(prefs("dark", 13));
    assert_eq!(store.set_aside(), Err(AsideError::Unsaved));
    assert_eq!(store.discard(), Err(AsideError::Unsaved));
    assert!(dir.file("prefs.json").exists() && !dir.file("prefs.json.bad").exists());
    assert_eq!(store.read(|p| p.font_size), 13);
    assert!(wrote(&store));

    // A folder in the way of `.bak.bad`: the `.bak` moves first, and its
    // refusal moves nothing.
    let main = bytes(&dir, "prefs.json");
    let bak = bytes(&dir, "prefs.json.bak");
    fs::create_dir_all(dir.file("prefs.json.bak.bad/in")).expect("a folder in the way");
    assert!(
        matches!(store.set_aside(), Err(AsideError::Io(_))),
        "a refused rename"
    );
    assert_eq!(bytes(&dir, "prefs.json"), main, "the file moved");
    assert_eq!(bytes(&dir, "prefs.json.bak"), bak);
    assert!(!dir.file("prefs.json.bad").exists());
    assert_eq!(store.read(|p| p.font_size), 13);
    // The store still knows its file: a save of the same value is skipped.
    store.set(prefs("dark", 13));
    assert!(!wrote(&store), "the file was taken as gone");
    fs::remove_dir_all(dir.file("prefs.json.bak.bad")).expect("clear the way");

    // A folder in the way of `.bad`: the `.bak` is set aside, the file
    // stays, and the file and the value still agree.
    fs::create_dir_all(dir.file("prefs.json.bad/in")).expect("a folder in the way");
    assert!(
        matches!(store.set_aside(), Err(AsideError::Io(_))),
        "a refused rename"
    );
    assert_eq!(bytes(&dir, "prefs.json"), main);
    assert_eq!(bytes(&dir, "prefs.json.bak.bad"), bak);
    assert_eq!(store.read(|p| p.font_size), 13);
    drop(store);

    // Another instance holds the folder: read-only, nothing moves.
    let dir = TempDir::new("aside-read-only");
    plant(&dir, "prefs.json", &bytes_of_prefs());
    let held = hold_lock(&dir);
    let (store, _) = open::<Prefs>(&dir);
    let read_only = Access::ReadOnly(ReadOnly::OtherInstance);
    assert_eq!(store.access(), read_only);
    assert_eq!(store.set_aside(), Err(AsideError::NotHeld(read_only)));
    assert_eq!(store.discard(), Err(AsideError::NotHeld(read_only)));
    assert!(dir.file("prefs.json").exists() && !dir.file("prefs.json.bad").exists());
    drop(held);
    assert_eq!(store.last_error(), None::<SaveError>);
}

/// A folder another instance took meanwhile (its lock file replaced, and
/// held): nothing moves, and the value is as it was.
#[test]
fn a_set_aside_in_a_lost_folder_moves_nothing() {
    let _spawns = super::no_spawns();
    let dir = TempDir::new("aside-lost");
    let (store, _) = open::<Prefs>(&dir);
    save(&store, prefs("dark", 12));
    save(&store, prefs("dark", 13));
    let main = bytes(&dir, "prefs.json");
    let bak = bytes(&dir, "prefs.json.bak");
    fs::remove_file(dir.file(".kui-persist.lock")).expect("remove the lock file");
    let held = hold_lock(&dir);

    assert_eq!(store.set_aside(), Err(AsideError::LockLost));
    assert_eq!(store.discard(), Err(AsideError::LockLost));
    assert_eq!(bytes(&dir, "prefs.json"), main);
    assert_eq!(bytes(&dir, "prefs.json.bak"), bak);
    assert!(!dir.file("prefs.json.bad").exists() && !dir.file("prefs.json.discarded").exists());
    assert_eq!(store.read(|p| p.font_size), 13);
    drop(held);
}

/// A store that saves without the folder's lock (a volume with no file
/// locks; a folder in the lock file's place stands in for one) does not
/// hold its folder: its files may be another instance's, and nothing
/// moves.
#[test]
fn an_unlocked_store_moves_nothing() {
    let dir = TempDir::new("aside-unlocked");
    fs::create_dir_all(dir.file(".kui-persist.lock")).expect("a folder where the lock goes");
    let (store, _) = open::<Prefs>(&dir);
    let access = store.access();
    assert!(matches!(access, Access::Unlocked(_)), "{access:?}");
    save(&store, prefs("dark", 12));
    let main = bytes(&dir, "prefs.json");
    assert_eq!(store.set_aside(), Err(AsideError::NotHeld(access)));
    assert_eq!(store.discard(), Err(AsideError::NotHeld(access)));
    assert_eq!(bytes(&dir, "prefs.json"), main);
    assert!(!dir.file("prefs.json.bad").exists() && !dir.file("prefs.json.discarded").exists());
    assert_eq!(store.read(|p| p.font_size), 12);
}

/// A file as a save of `prefs("dark", 12)` writes it.
fn bytes_of_prefs() -> Vec<u8> {
    super::envelope_bytes(
        "prefs",
        1,
        &serde_json::to_value(prefs("dark", 12)).expect("JSON"),
    )
}
