//! kui-persist: an app's state kept across runs as versioned JSON files.
//!
//! A [`Store<T>`] holds one value of a [`Persisted`] type and keeps it in
//! one file, `<NAME>.json`, in a folder the app names (KUI's app layer
//! passes the app's own data folder). The file is a small envelope around
//! the value, pretty-printed so a person can read and diff it:
//!
//! ```json
//! {
//!   "kui_persist": 1,
//!   "name": "settings",
//!   "version": 3,
//!   "written_unix": 1765310000,
//!   "data": {
//!     "theme": "dark"
//!   }
//! }
//! ```
//!
//! # Loading
//!
//! [`Store::open`] loads the file on the calling thread and never fails
//! because of what the file holds; [`Opened`] says what it found:
//! - a file at the type's [`Persisted::VERSION`] loads as it is;
//! - an older file goes through the type's [`Persisted::migrations`], in
//!   order, and the original is kept aside as `<NAME>.v<old>.json` before
//!   the first save replaces it, so a migration that gives wrong data can
//!   be undone by hand (the first original kept for a version stays: a
//!   later file of that version is migrated but not kept again);
//! - a file that does not parse, or whose migration fails, is renamed to
//!   `<NAME>.json.bad` (never copied), then the previous good file,
//!   `<NAME>.json.bak`, is tried the same way (a bad one is renamed to
//!   `<NAME>.json.bak.bad`), then the type's default; a refusing migration's
//!   reason reaches the app in [`Why::Refused`];
//! - a file written by a newer build (a higher version, or a newer
//!   envelope: any file that starts with a JSON object whose `kui_persist`
//!   is a whole number above 1) opens the store **read-only**: it
//!   loads a readable `.bak` or the default, saves, renames and removes
//!   nothing, and leaves the newer file where it is, so the newer build
//!   later finds its data untouched;
//! - a migration or a `Deserialize` that panics on a file makes it a bad
//!   file, as above, in a build that unwinds. A build that aborts on a
//!   panic (KUI's release profile) stops instead, at every launch until the
//!   file is removed: migrations return [`MigrateError`] and never panic.
//!
//! The `.bak` is one slot, rotated by each save, and it is read only when
//! `<NAME>.json` cannot be used.
//!
//! Every schema change bumps `VERSION`, additions included, so a file at
//! this build's version never holds a field this build does not know.
//!
//! # Saving
//!
//! [`Store::set`] and [`Store::update`] change the value in memory; the
//! process's save thread (`kui-persist`, made with the first store that
//! saves, parked while every store is clean) writes it:
//! - once the value has been quiet for [`StoreOptions::quiet`] (200 ms), or
//!   at the latest [`StoreOptions::ceiling`] (1 s) into a burst of changes,
//!   so a continuous drag saves once a second (a change reads no clock: the
//!   thread times the changes it sees, so the last of several saves up to
//!   one more quiet period after it);
//! - serialized under the store's lock into a buffer it reuses, then, outside
//!   the lock: skipped when the bytes equal the file's; parsed back, and
//!   refused if they would not load ([`SaveError::WouldNotLoad`]); written;
//! - a failed write keeps the previous file and is tried again after 5 s and
//!   30 s, then at the next change or flush ([`Store::last_error`] says why).
//!
//! A save writes `<NAME>.json.tmp` (mode 0600) and syncs it, makes the
//! current file the `.bak` with a hard link (no copy; a volume without hard
//! links renames it instead), renames the temporary file over `<NAME>.json`
//! (an atomic replace), and, for [`Durability::Full`], syncs the folder. A
//! [`Durability::Barrier`] save only orders its writes (`F_BARRIERFSYNC` on
//! Apple targets), and a flush makes it durable with one full sync. A
//! process killed at any point leaves the previous or the new value, never
//! a torn one; a failed save deletes its partial temporary file.
//!
//! [`flush_all`] saves every store's changes now and waits, within a bound
//! and taking no store's lock ([`Store::flush`] does it for one store);
//! [`save_all_soon`] starts every pending save now (with none pending, one
//! atomic load and nothing else); [`set_thread_hook`]
//! gives the save thread a function to run first (KUI's app layer sets its
//! scheduling class there). When the last handle of a store drops with a
//! change unsaved, the save thread saves it at once and then frees the
//! store's name; the drop itself does no file work.
//!
//! A process calls [`flush_all`] before it exits: the save thread is never
//! joined, so a change still unsaved when `main` returns, a dropped store's
//! included, is lost. KUI's app layer does it at every end of a run, within
//! 500 ms, **with kui-app's `session` feature** (which also starts pending
//! saves when the app resigns active or hides, or its window is covered,
//! and gives the save thread its scheduling class). An app built on kui-app without that
//! feature that keeps stores of its own calls `flush_all` itself.
//!
//! # One writer
//!
//! The first store opened in a folder takes an exclusive lock on the
//! folder's `.kui-persist.lock` for the rest of the process. Another
//! process that finds the lock taken (two runs of one program) opens its
//! stores read-only. Any other failure to take the lock (a volume that
//! cannot lock files, or a lock file that cannot be made or opened) gives
//! the store its writer role anyway, unguarded ([`Access::Unlocked`]), so
//! such users are not left read-only; such a store writes its temporary
//! files under names of its own process's, so a second unguarded writer
//! never removes or renames a file it is still writing. Before each save a
//! writer checks that the lock file is still the one it locked; one removed
//! or replaced is locked again. If another instance holds the new one, or
//! held it and wrote the file of a store open here (that file is not the one
//! its store last read or wrote, or cannot be read), the folder is that
//! instance's for the rest of the run: no store writes there again
//! ([`SaveError::LockLost`]), and later opens there are read-only. A
//! replaced lock file whose other instance wrote nothing keeps the folder
//! this process's. A read-only store's changes are never saved, and its flush, and every
//! [`flush_all`], says so ([`SaveError::ReadOnly`]) once it was changed.
//! Within one process a name opens once per folder at a time
//! ([`OpenError::AlreadyOpen`]).
//!
//! The folder is made with mode 0700 when it does not exist, and every file
//! a store writes has mode 0600 (a migrated original kept aside by a hard
//! link is the original file, with its own mode). Secrets belong in the
//! system keychain, never in a store.
//!
//! The crate prints and logs nothing: [`Opened`], [`Store::access`] and
//! [`Store::last_error`] carry what an app may want to report (KUI's app
//! layer warns of a read-only store, from [`Store::access`], at open). Its one
//! direct system call is the ordering sync, and a plain `fsync` where a
//! volume refuses `F_FULLFSYNC` (Apple targets only).

#![deny(unsafe_code)]

mod envelope;
mod fs;
mod load;
mod mark;
mod registry;
mod saver;
#[cfg(test)]
mod shim;
mod store;
mod sync;
#[cfg(target_vendor = "apple")]
mod sys;
mod write;

#[cfg(test)]
mod tests;

use std::fmt;

use serde::Serialize;
use serde::de::DeserializeOwned;

#[doc(hidden)]
#[cfg(feature = "testing")]
pub use saver::save_thread_passes;
pub use saver::{flush_all, save_all_soon, set_thread_hook};
#[doc(hidden)]
#[cfg(feature = "testing")]
pub use store::opens_on_this_thread;

/// Runs `f`, catching a panic. The panic's payload is forgotten, not
/// dropped: a payload whose own `Drop` panicked would abort.
pub(crate) fn caught<R>(f: impl FnOnce() -> R) -> Option<R> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .map_err(std::mem::forget)
        .ok()
}
pub use store::{
    Access, AsideError, Durability, Flushed, OpenError, Opened, Pull, ReadOnly, SaveError, Store,
    StoreOptions, Why,
};

/// A type kept in a [`Store`]: its file's name, its schema's version, and
/// the steps that bring an older file up to that version.
///
/// A stored type must survive a round trip through `serde_json::Value`: an
/// older file, or one whose `data` comes before its `version`, is read
/// through one. There a number past 64 bits (a large `u128` or `i128`)
/// becomes a float and no longer fits, and objects are sorted maps, so key
/// order inside `data` is not kept: keep ordered entries in a `Vec`, not
/// in a map that keeps insertion order.
pub trait Persisted: Serialize + DeserializeOwned + Default + Send + 'static {
    /// The file's stem: `"settings"` keeps the value in `settings.json`.
    /// 1 to 64 ASCII letters, digits, `-` and `_`. Names that differ only
    /// in case are one name: most Mac volumes ignore case. KUI keeps its
    /// own stores (window placement and view state) in the `kui` subfolder
    /// of the app's data folder, so an app's store may take any name; an
    /// app opens no store of its own in that subfolder.
    const NAME: &'static str;

    /// The schema's version, from 1. Bump it on **every** schema change,
    /// a new field included, and add the migration from the previous
    /// version.
    const VERSION: u32;

    /// The migrations, oldest first: entry `k` brings a file from version
    /// `k + 1` to `k + 2`, so there are exactly `VERSION - 1` of them. Each
    /// edits the stored value (the envelope's `data`) in place, and returns
    /// [`MigrateError`] for a file it cannot bring forward, never a panic.
    fn migrations() -> &'static [Migration] {
        &[]
    }
}

/// One schema step: edits a stored value from one version to the next.
///
/// It returns [`MigrateError`] for a file it cannot bring forward and never
/// panics: under `panic = "abort"` a panicking step stops the app at every
/// launch until the file is removed.
pub type Migration = fn(&mut serde_json::Value) -> Result<(), MigrateError>;

/// A migration's refusal: the file it was given cannot be brought forward.
/// The store treats the file as unreadable and says so with
/// [`Why::Refused`], which carries this refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateError {
    message: String,
}

impl MigrateError {
    /// A refusal with `message`, which says what the migration found.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// What the migration found.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for MigrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "migration refused the file: {}", self.message)
    }
}

impl std::error::Error for MigrateError {}
