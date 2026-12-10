//! The load chain: a bad file, a lost file, a newer build's file.

use std::fs;

use serde_json::json;

use super::{
    Layout, Prefs, TempDir, bytes, envelope_bytes, envelope_of, open, plant, prefs, save, wrote,
};
use crate::write::{Paths, Pending, save as write_save};
use crate::{Access, Opened, ReadOnly, Why};

/// Two saves, so `prefs.json` holds `second` and `prefs.json.bak` `first`.
fn two_saves(dir: &TempDir, first: &super::Prefs, second: &super::Prefs) {
    let (store, _) = open::<Prefs>(dir);
    save(&store, first.clone());
    save(&store, second.clone());
}

/// A truncated file falls back to the `.bak` and is renamed to
/// `.bad`, bytes intact; with both bad the store holds the default, and
/// the bad `.bak` is kept as `.bak.bad`.
#[test]
fn corrupt_falls_back() {
    let dir = TempDir::new("corrupt");
    let (a, b) = (prefs("light", 11), prefs("dark", 13));
    two_saves(&dir, &a, &b);
    let whole = bytes(&dir, "prefs.json");
    let torn = &whole[..whole.len() / 2];
    fs::write(dir.file("prefs.json"), torn).expect("tear the file");
    {
        let (store, opened) = open::<Prefs>(&dir);
        assert_eq!(opened, Opened::FromBackup(Why::Corrupt));
        assert_eq!(store.read(Clone::clone), a);
        assert_eq!(bytes(&dir, "prefs.json.bad"), torn);
        assert!(!dir.file("prefs.json").exists());
    }

    let dir = TempDir::new("corrupt-both");
    two_saves(&dir, &a, &b);
    fs::write(dir.file("prefs.json"), b"{").expect("tear the file");
    fs::write(dir.file("prefs.json.bak"), b"not json").expect("tear the backup");
    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::Defaulted(Why::Corrupt));
    assert_eq!(store.read(Clone::clone), Prefs::default());
    assert_eq!(bytes(&dir, "prefs.json.bad"), b"{");
    assert_eq!(bytes(&dir, "prefs.json.bak.bad"), b"not json");
}

/// The bad file is renamed, never linked or copied, so the next
/// save does not make it the `.bak`: after a corrupt file and a save, the
/// `.bak` is still the last good file.
#[test]
fn bad_renamed_not_linked() {
    let dir = TempDir::new("bad-renamed");
    let (a, b, c) = (prefs("light", 11), prefs("dark", 13), prefs("dim", 15));
    two_saves(&dir, &a, &b);
    let good_bak = bytes(&dir, "prefs.json.bak");
    fs::write(dir.file("prefs.json"), b"{\"kui_persist\":").expect("tear the file");
    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::FromBackup(Why::Corrupt));
    save(&store, c.clone());
    assert_eq!(bytes(&dir, "prefs.json.bak"), good_bak);
    drop(store);
    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(store.read(Clone::clone), c);
}

/// A bad file the load could not rename is renamed by the save before it
/// writes, so it never becomes the `.bak` either.
#[test]
fn a_bad_file_left_in_place_is_moved_before_the_save() {
    let dir = TempDir::new("bad-in-place");
    plant(&dir, "prefs.json", b"{ torn");
    plant(&dir, "prefs.json.bak", b"good bytes");
    let paths = Paths::new(dir.path(), "prefs");
    let mut pending = Pending {
        main_is_bad: true,
        aside: None,
    };
    write_save(&paths, &mut pending, b"new", crate::Durability::Full).expect("save");
    assert!(!pending.main_is_bad);
    assert_eq!(bytes(&dir, "prefs.json.bad"), b"{ torn");
    assert_eq!(bytes(&dir, "prefs.json.bak"), b"good bytes");
    assert_eq!(bytes(&dir, "prefs.json"), b"new");
}

/// With `<NAME>.json` gone (a run killed between moving it to `.bak` and
/// renaming the new file in), the `.bak` loads.
#[test]
fn missing_file_loads_the_bak() {
    let dir = TempDir::new("missing-main");
    let a = prefs("light", 11);
    plant(
        &dir,
        "prefs.json.bak",
        &envelope_bytes("prefs", 1, &serde_json::to_value(&a).expect("value")),
    );
    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::FromBackup(Why::Missing));
    assert_eq!(store.read(Clone::clone), a);
}

/// A version 9 file under a version 3 build opens the store
/// read-only on the defaults, or on a `.bak` this build reads; nothing is
/// written, and after a run with changes the newer file is byte for byte
/// what it was. The control: the same changes in a plain folder write.
#[test]
fn newer_file_read_only() {
    let dir = TempDir::new("newer");
    let newer = envelope_bytes("layout", 9, &json!({"font_size": 12, "panes": 4}));
    plant(&dir, "layout.json", &newer);
    // The folder's lock file is not the store's data: present from the
    // start, so the listings compare the store's files alone. A temporary
    // file a killed run left stays too: a read-only store tidies nothing.
    plant(&dir, ".kui-persist.lock", b"");
    plant(&dir, "layout.json.tmp", b"half");
    let before = dir.listing();
    {
        let (store, opened) = open::<Layout>(&dir);
        assert_eq!(opened, Opened::Defaulted(Why::NewerFile { version: 9 }));
        assert_eq!(
            store.access(),
            Access::ReadOnly(ReadOnly::NewerFile { version: 9 })
        );
        assert!(store.is_read_only());
        store.update(|layout| layout.font_size = 20);
        assert!(!wrote(&store), "a read-only store wrote");
    }
    assert_eq!(bytes(&dir, "layout.json"), newer);
    assert_eq!(dir.listing(), before);

    let older = Layout {
        font_size: 14,
        columns: vec![90],
    };
    plant(
        &dir,
        "layout.json.bak",
        &envelope_bytes("layout", 3, &serde_json::to_value(&older).expect("value")),
    );
    let before = dir.listing();
    {
        let (store, opened) = open::<Layout>(&dir);
        assert_eq!(opened, Opened::FromBackup(Why::NewerFile { version: 9 }));
        assert_eq!(store.read(Clone::clone), older);
        store.update(|layout| layout.font_size = 20);
        assert!(!wrote(&store));
    }
    assert_eq!(bytes(&dir, "layout.json"), newer);
    assert_eq!(dir.listing(), before);

    let control = TempDir::new("newer-control");
    let (store, _) = open::<Layout>(&control);
    assert_eq!(store.access(), Access::Writer);
    store.update(|layout| layout.font_size = 20);
    assert!(wrote(&store));
    assert_eq!(envelope_of(&control, "layout.json")["version"], 3);
}

/// A newer `.bak` behind an unusable file also makes the store read-only
/// (a save would otherwise replace it at the next link), and the unusable
/// file stays where it is: a read-only store renames nothing.
#[test]
fn a_newer_bak_makes_the_store_read_only() {
    let dir = TempDir::new("newer-bak");
    plant(&dir, ".kui-persist.lock", b"");
    plant(&dir, "layout.json", b"torn");
    let newer = envelope_bytes("layout", 7, &json!({"x": 1}));
    plant(&dir, "layout.json.bak", &newer);
    let before = dir.listing();
    let (store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Defaulted(Why::NewerFile { version: 7 }));
    assert!(store.is_read_only());
    store.update(|layout| layout.font_size = 2);
    assert!(!wrote(&store));
    assert_eq!(dir.listing(), before);
    assert_eq!(bytes(&dir, "layout.json"), b"torn");
    assert_eq!(bytes(&dir, "layout.json.bak"), newer);
}

/// Temporary files a killed run left are removed at open, and a save goes
/// through with them planted.
#[test]
fn stale_temporary_files_are_removed() {
    let dir = TempDir::new("stale");
    plant(&dir, "prefs.json.tmp", b"half");
    plant(&dir, "prefs.json.bak.tmp", b"half");
    let (store, _) = open::<Prefs>(&dir);
    assert!(!dir.file("prefs.json.tmp").exists());
    assert!(!dir.file("prefs.json.bak.tmp").exists());
    plant(&dir, "prefs.json.tmp", b"half again");
    plant(&dir, "prefs.json.bak.tmp", b"half again");
    save(&store, prefs("dark", 12));
    save(&store, prefs("dark", 14));
    assert_eq!(
        dir.listing(),
        [".kui-persist.lock", "prefs.json", "prefs.json.bak"]
    );
}

/// Behind a newer build's file the chain renames nothing, not even a bad
/// `.bak`: the folder is exactly as it was.
#[test]
fn a_newer_file_renames_nothing() {
    let dir = TempDir::new("newer-renames");
    let newer = envelope_bytes("layout", 9, &json!({"x": 1}));
    plant(&dir, ".kui-persist.lock", b"");
    plant(&dir, "layout.json", &newer);
    plant(&dir, "layout.json.bak", b"torn");
    let before = dir.listing();
    let (store, opened) = open::<Layout>(&dir);
    assert_eq!(opened, Opened::Defaulted(Why::NewerFile { version: 9 }));
    assert!(store.is_read_only());
    assert_eq!(dir.listing(), before);
    assert_eq!(bytes(&dir, "layout.json.bak"), b"torn");
}

/// A bad file the load could not rename (something already holds the
/// `.bad` name) stays owed: the save fails rather than make it the `.bak`,
/// and once the name is free the save renames it and goes on.
#[test]
fn a_bad_file_the_load_cannot_rename_is_renamed_by_the_save() {
    let dir = TempDir::new("rename-owed");
    let (a, b, c) = (prefs("light", 11), prefs("dark", 13), prefs("dim", 15));
    two_saves(&dir, &a, &b);
    let good_bak = bytes(&dir, "prefs.json.bak");
    fs::write(dir.file("prefs.json"), b"{ torn").expect("tear the file");
    fs::create_dir(dir.file("prefs.json.bad")).expect("block the .bad name");
    fs::write(dir.file("prefs.json.bad").join("keep"), b"x").expect("fill it");
    let (store, opened) = open::<Prefs>(&dir);
    assert_eq!(opened, Opened::FromBackup(Why::Corrupt));
    assert_eq!(bytes(&dir, "prefs.json"), b"{ torn");
    store.set(c.clone());
    assert!(
        store.save_now().is_err(),
        "saved with the bad file in place"
    );
    assert_eq!(bytes(&dir, "prefs.json.bak"), good_bak);
    assert_eq!(bytes(&dir, "prefs.json"), b"{ torn");
    fs::remove_dir_all(dir.file("prefs.json.bad")).expect("free the name");
    assert!(wrote(&store));
    assert_eq!(bytes(&dir, "prefs.json.bad"), b"{ torn");
    assert_eq!(bytes(&dir, "prefs.json.bak"), good_bak);
    drop(store);
    assert_eq!(open::<Prefs>(&dir).0.read(Clone::clone), c);
}
