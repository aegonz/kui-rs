//! The crate's tests: each makes its own folder under the system's
//! temporary folder and removes it when done.

mod aside;
mod envelope;
mod kill;
mod load;
mod lock;
mod migrate;
#[cfg(unix)]
mod modes;
#[cfg(unix)]
mod perms;
mod protocol;
mod thread;
mod write;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::store::Saved;
use crate::{MigrateError, Migration, Persisted, Store, StoreOptions};

/// Child processes this test binary starts. A child being started holds a
/// copy of each of the process's open files until it runs its program, so a
/// lock dropped meanwhile (flock locks belong to the open file, not the
/// handle) is let go a moment late. A test that starts children holds this
/// for writing; a test that drops a lock and needs it free at once holds it
/// for reading.
static SPAWNS: RwLock<()> = RwLock::new(());

/// Held while a test starts child processes.
pub(super) fn spawns() -> RwLockWriteGuard<'static, ()> {
    SPAWNS.write().unwrap_or_else(PoisonError::into_inner)
}

/// Held while a test needs a lock it drops to be free at once: no child is
/// being started meanwhile.
pub(super) fn no_spawns() -> RwLockReadGuard<'static, ()> {
    SPAWNS.read().unwrap_or_else(PoisonError::into_inner)
}

/// A folder of its own for one test, removed on drop.
pub(super) struct TempDir(PathBuf);

impl TempDir {
    pub(super) fn new(test: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("kui-persist-{test}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }

    /// Whether this process is held to file modes here. Root is not, and a
    /// test that forces an error with a mode then proves nothing: it says
    /// so and is skipped. The probe leaves the folder made and empty.
    #[cfg(unix)]
    pub(super) fn modes_enforced(&self, test: &str) -> bool {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(&self.0).expect("make the folder");
        let probe = self.0.join("mode-probe");
        fs::write(&probe, b"x").expect("write the probe");
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o000)).expect("chmod");
        let enforced = fs::File::open(&probe).is_err();
        fs::remove_file(&probe).expect("remove the probe");
        if !enforced {
            eprintln!("{test}: file modes are not enforced here (root?); skipped");
        }
        enforced
    }

    pub(super) fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// The folder's file names, sorted.
    pub(super) fn listing(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .expect("read the test folder")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A plain store at version 1.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Prefs {
    pub(super) theme: String,
    pub(super) font_size: u32,
    pub(super) recent: Vec<String>,
}

impl Persisted for Prefs {
    const NAME: &'static str = "prefs";
    const VERSION: u32 = 1;
}

pub(super) fn prefs(theme: &str, font_size: u32) -> Prefs {
    Prefs {
        theme: theme.to_owned(),
        font_size,
        recent: vec!["notes.txt".to_owned(), "plan.md".to_owned()],
    }
}

/// A store at version 3 with two migrations: v1 named the size `size`;
/// v2 renamed it `font_size`; v3 added `columns`.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Layout {
    pub(super) font_size: u32,
    pub(super) columns: Vec<u32>,
}

impl Persisted for Layout {
    const NAME: &'static str = "layout";
    const VERSION: u32 = 3;

    fn migrations() -> &'static [Migration] {
        &[layout_v1_to_v2, layout_v2_to_v3]
    }
}

fn object(value: &mut Value) -> Result<&mut serde_json::Map<String, Value>, MigrateError> {
    value
        .as_object_mut()
        .ok_or_else(|| MigrateError::new("the value is not an object"))
}

fn layout_v1_to_v2(value: &mut Value) -> Result<(), MigrateError> {
    let fields = object(value)?;
    let size = fields
        .remove("size")
        .ok_or_else(|| MigrateError::new("no size"))?;
    fields.insert("font_size".to_owned(), size);
    Ok(())
}

fn layout_v2_to_v3(value: &mut Value) -> Result<(), MigrateError> {
    object(value)?.insert("columns".to_owned(), json!([120, 80]));
    Ok(())
}

/// An envelope as a file holds it, with the given fields.
pub(super) fn envelope_bytes(name: &str, version: u32, data: &Value) -> Vec<u8> {
    serde_json::to_vec_pretty(&json!({
        "kui_persist": 1,
        "name": name,
        "version": version,
        "written_unix": 1_700_000_000_u64,
        "data": data,
    }))
    .expect("serialize a test envelope")
}

/// Writes a file into `dir` (made if missing).
pub(super) fn plant(dir: &TempDir, name: &str, bytes: &[u8]) {
    fs::create_dir_all(dir.path()).expect("make the test folder");
    fs::write(dir.file(name), bytes).expect("plant a file");
}

/// The file's bytes; panics when it is missing.
pub(super) fn bytes(dir: &TempDir, name: &str) -> Vec<u8> {
    fs::read(dir.file(name)).unwrap_or_else(|e| panic!("read {name}: {e}"))
}

/// The file's envelope, parsed.
pub(super) fn envelope_of(dir: &TempDir, name: &str) -> Value {
    serde_json::from_slice(&bytes(dir, name)).expect("the file is JSON")
}

/// Options whose quiet period and ceiling never pass in a test: only the
/// test's own saves write.
pub(super) fn manual() -> StoreOptions {
    StoreOptions {
        quiet: HOUR,
        ceiling: HOUR,
        ..StoreOptions::default()
    }
}

pub(super) const HOUR: std::time::Duration = std::time::Duration::from_hours(1);

/// Opens `T`'s store in `dir`, saving only when the test says.
pub(super) fn open<T: Persisted>(dir: &TempDir) -> (Store<T>, crate::Opened) {
    Store::<T>::open(dir.path(), manual()).expect("open the store")
}

/// Saves `store`: whether it wrote, and made it durable (a save whose
/// folder sync failed fails the test).
pub(super) fn wrote<T: Persisted>(store: &Store<T>) -> bool {
    match store.save_now().expect("save") {
        Saved::Nothing => false,
        Saved::Durable | Saved::Ordered => true,
        Saved::FolderNotSynced(kind) => panic!("the folder did not sync: {kind:?}"),
    }
}

/// Sets `value` and saves it, asserting that it wrote.
/// Whether `done` comes true within 5 s, polled.
pub(super) fn eventually(mut done: impl FnMut() -> bool) -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    done()
}

/// The `font_size` the store's file holds, if it holds one.
pub(super) fn saved_size(dir: &TempDir) -> Option<u64> {
    let bytes = fs::read(dir.file("prefs.json")).ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()?["data"]["font_size"].as_u64()
}

pub(super) fn save<T: Persisted>(store: &Store<T>, value: T) {
    store.set(value);
    assert!(wrote(store), "the save wrote nothing");
}

/// A stored type that is not `Clone`.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct NotClone;

impl Persisted for NotClone {
    const NAME: &'static str = "not-clone";
    const VERSION: u32 = 1;
}

/// A store is a handle any thread may hold, cloned whatever `T` is.
const _: () = {
    const fn handle<S: Send + Sync + Clone>() {}
    let _ = handle::<Store<Prefs>>;
    let _ = handle::<Store<NotClone>>;
};
