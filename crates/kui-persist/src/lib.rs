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
//!   be undone by hand;
//! - a file that does not parse, or whose migration fails, is renamed to
//!   `<NAME>.json.bad` (never copied), then the previous good file,
//!   `<NAME>.json.bak`, is tried the same way (a bad one is renamed to
//!   `<NAME>.json.bak.bad`), then the type's default;
//! - a file written by a newer build (a higher version, or a newer
//!   envelope: any file that starts with a JSON object whose `kui_persist`
//!   is a whole number above 1) opens the store **read-only**: it
//!   loads a readable `.bak` or the default, saves, renames and removes
//!   nothing, and leaves the newer file where it is, so the newer build
//!   later finds its data untouched;
//! - a migration or a `Deserialize` that panics on a file makes it a bad
//!   file, as above, in a build that unwinds.
//!
//! Every schema change bumps `VERSION`, additions included, so a file at
//! this build's version never holds a field this build does not know.
//!
//! # Saving
//!
//! A save writes `<NAME>.json.tmp` (mode 0600) and syncs it to the drive,
//! makes the current file the `.bak` with a hard link (no copy), renames
//! the temporary file over `<NAME>.json` (an atomic replace), and syncs the
//! folder. A process killed at any point leaves `<NAME>.json` holding the
//! previous or the new value, never a torn one; a failed save deletes its
//! partial temporary file.
//!
//! # One writer
//!
//! The first store opened in a folder takes an exclusive lock on the
//! folder's `.kui-persist.lock` for the rest of the process. Another
//! process that finds the lock taken (two runs of one program) opens its
//! stores read-only. A volume that cannot lock files at all gives the store
//! its writer role anyway, unguarded ([`Access::Unlocked`]), so such users
//! are not left read-only. Within one process a name opens once per folder
//! at a time ([`OpenError::AlreadyOpen`]).
//!
//! The folder is made with mode 0700 when it does not exist, and every file
//! a store writes has mode 0600 (a migrated original kept aside by a hard
//! link is the original file, with its own mode). Secrets belong in the
//! system keychain, never in a store.
//!
//! The crate prints and logs nothing: [`Opened`] and [`Store::access`]
//! carry what an app may want to report.

mod envelope;
mod fs;
mod load;
mod registry;
mod store;
mod write;

#[cfg(test)]
mod tests;

use std::fmt;

use serde::Serialize;
use serde::de::DeserializeOwned;

pub use store::{Access, OpenError, Opened, ReadOnly, Store, StoreOptions, Why};

/// A type kept in a [`Store`]: its file's name, its schema's version, and
/// the steps that bring an older file up to that version.
pub trait Persisted: Serialize + DeserializeOwned + Default + Send + 'static {
    /// The file's stem: `"settings"` keeps the value in `settings.json`.
    /// 1 to 64 ASCII letters, digits, `-` and `_`. Names that differ only
    /// in case are one name: most Mac volumes ignore case.
    const NAME: &'static str;

    /// The schema's version, from 1. Bump it on **every** schema change,
    /// a new field included, and add the migration from the previous
    /// version.
    const VERSION: u32;

    /// The migrations, oldest first: entry `k` brings a file from version
    /// `k + 1` to `k + 2`, so there are exactly `VERSION - 1` of them. Each
    /// edits the stored value (the envelope's `data`) in place.
    fn migrations() -> &'static [Migration] {
        &[]
    }
}

/// One schema step: edits a stored value from one version to the next.
pub type Migration = fn(&mut serde_json::Value) -> Result<(), MigrateError>;

/// A migration's refusal: the file it was given cannot be brought forward.
/// The store then treats the file as unreadable.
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
