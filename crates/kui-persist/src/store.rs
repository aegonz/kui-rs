//! The store: one value, its file, and who may write it.

use std::fmt;
use std::io;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::registry::{self, Lock, Registration};
use crate::write::{self, Paths, Pending, Replaced};
use crate::{Persisted, envelope, fs, load};

/// How a store writes its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreOptions {
    /// Indented JSON a person can read and diff (the default), or one line.
    pub pretty: bool,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self { pretty: true }
    }
}

/// What [`Store::open`] loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    /// `<NAME>.json`, at this build's version.
    Loaded,
    /// `<NAME>.json` at the older version `from`, migrated. Its original
    /// is kept as `<NAME>.v<from>.json` before the first save.
    Migrated { from: u32 },
    /// `<NAME>.json` could not be used, for the reason given; its `.bak`
    /// was loaded instead (migrated if it was older).
    FromBackup(Why),
    /// Neither file could be used, for the reason given: the type's
    /// default.
    Defaulted(Why),
}

/// Why the store did not load `<NAME>.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// There was no file: a first run, or the file was removed.
    Missing,
    /// The file did not parse, did not fit the type, or a migration
    /// refused it. A store that writes its folder renames it to
    /// `<NAME>.json.bad` (a bad `.bak` to `<NAME>.json.bak.bad`); a
    /// read-only one leaves it.
    Corrupt,
    /// A newer build wrote the file: the store is read-only and leaves the
    /// file as it is. `version` is the file's version when it gives one as
    /// a number; a newer envelope may not, and then it is 0.
    NewerFile { version: u32 },
}

/// Whether a store saves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// This process holds the folder's lock: the store saves.
    Writer,
    /// The folder's lock could not be taken for a reason other than another
    /// instance holding it (a volume with no file locks, say): the store
    /// saves, unguarded against a second instance.
    Unlocked(io::ErrorKind),
    /// The store loads but never saves.
    ReadOnly(ReadOnly),
}

/// Why a store never saves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOnly {
    /// Another process (another run of the program) holds the folder.
    OtherInstance,
    /// A newer build's file was found and is left as it is; `version` as
    /// in [`Why::NewerFile`].
    NewerFile { version: u32 },
}

/// Why [`Store::open`] gave no store. What a file holds never fails an
/// open: an unusable file falls back to the `.bak`, then to the default.
#[derive(Debug)]
pub enum OpenError {
    /// The folder could not be made, or its path read.
    Folder(io::Error),
    /// A store of this name is open in this folder already, in this
    /// process.
    AlreadyOpen,
    /// The type breaks a rule of [`Persisted`]: its `NAME`, its `VERSION`,
    /// or the number of its migrations.
    Schema(&'static str),
    /// A file exists but could not be read (a permission or I/O error, not
    /// a parse failure). It is left as it is.
    Read { path: PathBuf, error: io::Error },
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Folder(e) => write!(f, "the store's folder could not be made: {e}"),
            Self::AlreadyOpen => f.write_str("a store of this name is already open in this folder"),
            Self::Schema(rule) => write!(f, "the stored type breaks a rule: {rule}"),
            Self::Read { path, error } => {
                write!(f, "{} could not be read: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for OpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Folder(e) | Self::Read { error: e, .. } => Some(e),
            Self::AlreadyOpen | Self::Schema(_) => None,
        }
    }
}

/// One value of `T`, kept in `<T::NAME>.json` in a folder.
///
/// A store is a handle: clones share the value, and it is `Send` and
/// `Sync`. Writes ([`set`](Self::set), [`update`](Self::update)) and reads
/// ([`read`](Self::read)) take the store's lock for as long as they run:
/// keep their closures short, and never call the same store from inside
/// one (the lock is not re-entrant, so that deadlocks).
pub struct Store<T> {
    shared: Arc<Shared<T>>,
}

impl<T> fmt::Debug for Store<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("file", &self.shared.paths.main)
            .field("access", &self.shared.access)
            .finish_non_exhaustive()
    }
}

impl<T> Clone for Store<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

struct Shared<T> {
    paths: Paths,
    options: StoreOptions,
    access: Access,
    state: Mutex<State<T>>,
    /// Frees the name in the folder when the last handle drops.
    _registration: Registration,
}

struct State<T> {
    value: T,
    /// Changed since the last save.
    dirty: bool,
    /// The file's bytes, reused from save to save.
    buffer: Vec<u8>,
    pending: Pending,
}

impl<T: Persisted> Store<T> {
    /// Opens the store kept in `dir` (made with mode 0700 when missing) and
    /// loads its value on the calling thread, through the chain the crate
    /// docs describe.
    pub fn open(dir: &Path, options: StoreOptions) -> Result<(Self, Opened), OpenError> {
        check_schema::<T>()?;
        let dir = fs::make_folder(dir).map_err(OpenError::Folder)?;
        let (registration, lock) =
            registry::register(&dir, T::NAME).ok_or(OpenError::AlreadyOpen)?;
        let paths = Paths::new(&dir, T::NAME);
        let loaded = load::load::<T>(&paths, lock != Lock::Taken)?;
        let access = match (lock, loaded.newer) {
            (Lock::Taken, _) => Access::ReadOnly(ReadOnly::OtherInstance),
            (_, Some(version)) => Access::ReadOnly(ReadOnly::NewerFile { version }),
            (Lock::Held, None) => Access::Writer,
            (Lock::Failed(kind), None) => Access::Unlocked(kind),
        };
        if !matches!(access, Access::ReadOnly(_)) {
            // Left by a run killed mid-save. Only a store that writes tidies;
            // a save removes them again, so a failure here costs nothing.
            let _ = fs::remove(&paths.tmp);
            let _ = fs::remove(&paths.bak_tmp);
        }
        let store = Self {
            shared: Arc::new(Shared {
                paths,
                options,
                access,
                state: Mutex::new(State {
                    value: loaded.value,
                    dirty: false,
                    buffer: Vec::new(),
                    pending: loaded.pending,
                }),
                _registration: registration,
            }),
        };
        Ok((store, loaded.opened))
    }

    /// Calls `f` with the value, under the store's lock.
    pub fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.lock().value)
    }

    /// Replaces the value. The replaced one drops after the lock is
    /// released.
    pub fn set(&self, value: T) {
        let old = {
            let mut state = self.lock();
            state.dirty = true;
            mem::replace(&mut state.value, value)
        };
        drop(old);
    }

    /// Edits the value in place, under the store's lock.
    pub fn update(&self, edit: impl FnOnce(&mut T)) {
        let mut state = self.lock();
        state.dirty = true;
        edit(&mut state.value);
    }

    /// Whether, and how, the store saves.
    pub fn access(&self) -> Access {
        self.shared.access
    }

    /// Whether the store never saves: another instance holds its folder, or
    /// a newer build wrote its file.
    pub fn is_read_only(&self) -> bool {
        matches!(self.shared.access, Access::ReadOnly(_))
    }

    /// Writes the value if it changed since the last save, on the calling
    /// thread, under the store's lock. A read-only or unchanged store
    /// writes nothing. On an error the value stays unsaved and the previous
    /// file stays in place; once the new file has replaced it, the save
    /// counts as made even if the folder's sync then failed.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the tests are its only caller in this build")
    )]
    pub(crate) fn save_now(&self) -> io::Result<Saved> {
        if self.is_read_only() {
            return Ok(Saved::Nothing);
        }
        let mut state = self.lock();
        if !state.dirty {
            return Ok(Saved::Nothing);
        }
        let State {
            value,
            buffer,
            pending,
            ..
        } = &mut *state;
        envelope::encode(
            value,
            T::NAME,
            T::VERSION,
            unix_now(),
            self.shared.options.pretty,
            buffer,
        )
        .map_err(io::Error::other)?;
        let replaced = write::save(&self.shared.paths, pending, buffer)?;
        state.dirty = false;
        Ok(match replaced {
            Replaced::Durable => Saved::Durable,
            Replaced::FolderNotSynced(e) => Saved::FolderNotSynced(e.kind()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        // A writer that panicked leaves the value as far as it got; the
        // store keeps working with it.
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a save did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Saved {
    /// Nothing to write: unchanged, or read-only.
    Nothing,
    /// The new file replaced the old one and is on the drive.
    Durable,
    /// The new file replaced the old one, but the folder's sync failed: a
    /// power loss could still undo the rename.
    FolderNotSynced(io::ErrorKind),
}

/// The trait's rules, checked before anything touches the disk.
fn check_schema<T: Persisted>() -> Result<(), OpenError> {
    let name = T::NAME;
    // No dot: `prefs.v1` would be the file `prefs`'s migration keeps aside.
    let name_ok = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !name_ok {
        return Err(OpenError::Schema(
            "NAME is 1 to 64 ASCII letters, digits, '-' or '_'",
        ));
    }
    if T::VERSION == 0 {
        return Err(OpenError::Schema("VERSION starts at 1"));
    }
    if T::migrations().len() != (T::VERSION - 1) as usize {
        return Err(OpenError::Schema(
            "migrations() holds exactly VERSION - 1 steps",
        ));
    }
    Ok(())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
