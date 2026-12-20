//! The store: one value, its file, and who may write it.

use std::fmt;
use std::io;
use std::mem;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::envelope::{self, Decoded};
use crate::mark::{self, Mark};
use crate::registry::{self, Lock, Registration, Saving, Seen, Settled, Track};
use crate::saver::{self, Closed, DIRTY_STORES, Debt, Due, Job, Mode, Outcome, Tick, Written};
use crate::write::{self, Paths, Pending, Replaced};
use crate::{MigrateError, Persisted, caught, fs, load};

/// How a store saves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreOptions {
    /// How long the value must stay unchanged before it is saved: a lone
    /// change saves this long after it. 200 ms by default.
    ///
    /// A change reads no clock (it is one atomic step on the UI thread):
    /// the save thread times the quiet period from when it first sees the
    /// newest change, at its wake (a burst's first change wakes it) or at
    /// its next look, which is each time the period it timed ends. So a
    /// lone change saves `quiet` after it, and the last of several saves
    /// between `quiet` and twice `quiet` after it: at most one more quiet
    /// period of changes at risk if the process dies. Both are also late by
    /// the thread's own delays, as the ceiling is.
    pub quiet: Duration,
    /// The longest a change waits while changes keep coming: a continuous
    /// drag saves once per ceiling. 1 s by default.
    ///
    /// Timed from when the save thread first sees the burst, at its wake
    /// by the burst's first change: late by the wake's latency, or, when
    /// the thread is busy, by the rest of what it is doing. That is the
    /// saves of the other stores due in the same pass (and of this one,
    /// when the burst opened during its save), a flush's short wait for a
    /// store another thread holds (20 ms at most), and the folder syncs a
    /// flush owes.
    pub ceiling: Duration,
    /// How far each save reaches. [`Durability::Full`] by default.
    pub durability: Durability,
    /// Indented JSON a person can read and diff (the default), or one line.
    pub pretty: bool,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            quiet: Duration::from_millis(200),
            ceiling: Duration::from_secs(1),
            durability: Durability::Full,
            pretty: true,
        }
    }
}

/// How far a save reaches before it counts as made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Durability {
    /// To the drive itself (`F_FULLFSYNC` on Apple targets), its rename
    /// included: a power loss keeps the new file. For an app's own stores.
    Full,
    /// In order only (`F_BARRIERFSYNC` on Apple targets, `fsync` elsewhere),
    /// with no flush of the drive's cache: a power loss keeps the previous
    /// or the new file. A flush makes every such save durable with one full
    /// sync. For view state that changes often.
    Barrier,
}

/// What a flush did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flushed {
    /// The changes are in their files, made durable.
    Saved,
    /// There was nothing to save.
    Clean,
    /// The wait passed its bound; each file holds its last good save.
    TimedOut,
    /// A save failed or was refused; the file holds its last good save.
    Failed(SaveError),
}

/// Why a store's latest change is not in its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SaveError {
    /// The file system refused a step (a full disk, a read-only volume).
    /// The save is tried again after 5 s and after 30 s, then at the next
    /// change or flush.
    Io(io::ErrorKind),
    /// The value's bytes would not load back as the same value (a NaN or
    /// infinite float, which JSON writes as `null`; a `Serialize` that
    /// does not match its `Deserialize`; a panic in either): nothing is
    /// written, and nothing is tried again until the value changes.
    WouldNotLoad,
    /// A write to the value panicked part way, and the half-made value is
    /// not saved: after an `update`, nothing is until a
    /// [`set`](Store::set) replaces the whole value; after the pull, until
    /// the pull next completes.
    Interrupted,
    /// The folder's lock file was removed or replaced, and another instance
    /// took the new one, or held it and wrote the file of a store open here
    /// (that file is not the one its store last read or wrote, or cannot be
    /// read). That instance may have written the folder's files, so no store
    /// of this process writes there again: each change stays unsaved, is
    /// tried only when the value changes again, and every flush says so. A
    /// store opened in the folder after that is read-only
    /// ([`ReadOnly::OtherInstance`]).
    LockLost,
    /// The store is read-only, for this reason, and its value was changed:
    /// the change is never saved. [`Store::access`] tells the app at open.
    ReadOnly(ReadOnly),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(kind) => write!(f, "the save failed: {kind}"),
            Self::WouldNotLoad => f.write_str("the value would not load back, so it was not saved"),
            Self::Interrupted => f.write_str("a write to the value panicked, so it was not saved"),
            Self::LockLost => f.write_str(
                "another instance took the folder's lock, or wrote its files under a replaced lock",
            ),
            Self::ReadOnly(ReadOnly::OtherInstance) => {
                f.write_str(
                    "another instance holds or took the folder, or writes this store's file, so changes are not saved",
                )
            }
            Self::ReadOnly(ReadOnly::NewerFile { .. }) => {
                f.write_str("a newer build wrote the file, so changes are not saved")
            }
        }
    }
}

impl std::error::Error for SaveError {}

/// Why [`Store::set_aside`] or [`Store::discard`] refused, or stopped part
/// way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AsideError {
    /// The store does not hold its folder: it is read-only, or it writes
    /// without the folder's lock, where its files may be another
    /// instance's. Nothing was moved.
    NotHeld(Access),
    /// The value has a change not yet saved. Nothing was moved.
    Unsaved,
    /// The folder's lock was lost ([`SaveError::LockLost`]). Nothing was
    /// moved.
    LockLost,
    /// The file system refused a rename, or the folder's lock file could
    /// not be made. The `.bak` may be moved and the file not; the file, the
    /// value and what the store knows of the file still agree.
    Io(io::ErrorKind),
}

impl fmt::Display for AsideError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotHeld(_) => f.write_str("the store does not hold its folder"),
            Self::Unsaved => f.write_str("the store has a change not yet saved"),
            Self::LockLost => SaveError::LockLost.fmt(f),
            Self::Io(kind) => write!(f, "the files could not be moved: {kind}"),
        }
    }
}

impl std::error::Error for AsideError {}

/// What [`Store::set_aside`] and [`Store::discard`] do with the files.
#[derive(Clone, Copy)]
enum Away {
    /// Rename them to `.bad` and `.bak.bad`.
    Aside,
    /// Rename them to `.discarded` and `.bak.discarded`.
    Discard,
}

/// A store's pull: run on the save thread, under the store's lock, just
/// before each save, to bring in state kept elsewhere (a hand-off slot).
///
/// It must not call its own store (the lock is held: that deadlocks). A
/// flush, a [`flush_all`](crate::flush_all) or a store's open called from
/// it returns at once ([`Flushed::TimedOut`], or the open's
/// [`OpenError::AlreadyOpen`] for a name still closing): the save thread
/// cannot wait for itself.
pub type Pull<T> = Box<dyn Fn(&mut T) + Send + Sync>;

/// What [`Store::open`] loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    /// `<NAME>.json`, at this build's version.
    Loaded,
    /// `<NAME>.json` at the older version `from`, migrated. Its original
    /// is kept as `<NAME>.v<from>.json` before the first save, unless one
    /// is kept for that version already (the first one kept stays).
    Migrated { from: u32 },
    /// `<NAME>.json` could not be used, for the reason given; its `.bak`
    /// was loaded instead (migrated if it was older).
    FromBackup(Why),
    /// Neither file could be used: the type's default. The reason is the
    /// main file's, or the `.bak`'s when there was no main file;
    /// [`Why::NewerFile`] when either is a newer build's.
    Defaulted(Why),
}

/// Why the store did not load `<NAME>.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Why {
    /// There was no file: a first run, or the file was removed.
    Missing,
    /// The file did not parse, or did not fit the type (after its
    /// migrations, if it was older), or reading it panicked. A store that
    /// writes its folder renames it to `<NAME>.json.bad` (a bad `.bak` to
    /// `<NAME>.json.bak.bad`); a read-only one leaves it.
    Corrupt,
    /// A migration refused the file, which is then treated as
    /// [`Corrupt`](Self::Corrupt) is: `from` is the version that step
    /// brings forward, `error` what it said.
    Refused { from: u32, error: MigrateError },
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
    /// Another process (another run of the program) holds the folder, or
    /// took it from this one ([`SaveError::LockLost`]), or kept writing the
    /// store's file while it loaded, or the file's identity could not be
    /// settled at open.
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
    /// process (or its last handle dropped and its final save is still
    /// running past the open's wait: half a second, twice at most when a
    /// save the wait gave up on was already under way).
    AlreadyOpen,
    /// The type breaks a rule of [`Persisted`]: its `NAME`, its `VERSION`,
    /// or the number of its migrations.
    Schema(&'static str),
    /// A file exists but could not be read (a permission or I/O error, not
    /// a parse failure). It is left as it is.
    Read { path: PathBuf, error: io::Error },
    /// The process's save thread could not be made.
    Thread(io::Error),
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
            Self::Thread(e) => write!(f, "the save thread could not be made: {e}"),
        }
    }
}

impl std::error::Error for OpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Folder(e) | Self::Read { error: e, .. } | Self::Thread(e) => Some(e),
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
///
/// A change is saved on the process's save thread (`kui-persist`) once the
/// value has been quiet for [`StoreOptions::quiet`], or at the latest
/// [`StoreOptions::ceiling`] after the first change of a burst, both timed
/// from when the thread first sees the change (see their docs). The thread
/// serializes the value under the store's lock into a buffer it reuses,
/// skips the write when the bytes equal the file's, parses them back
/// before they replace the file, and writes outside the lock.
///
/// When the last handle drops with a change unsaved, the save thread saves
/// it at once and then frees the store's name; the drop itself does no
/// file work. A final save that fails is retried as any failed save is, and
/// by every [`flush_all`](crate::flush_all), which reports it. A store of
/// the same name opened meanwhile waits for that save, half a second (a
/// second if the save is under way when that runs out); if the save fails,
/// the open gives the change up (the next `flush_all` reports the loss)
/// and loads the last good file.
pub struct Store<T: Persisted> {
    shared: Arc<Shared<T>>,
}

impl<T: Persisted> fmt::Debug for Store<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("file", &self.shared.paths.main)
            .field("access", &self.shared.access)
            .finish_non_exhaustive()
    }
}

impl<T: Persisted> Clone for Store<T> {
    fn clone(&self) -> Self {
        self.shared.handles.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T: Persisted> Drop for Store<T> {
    fn drop(&mut self) {
        if self.shared.handles.fetch_sub(1, Ordering::AcqRel) == 1 {
            Shared::release(&self.shared);
        }
    }
}

struct Shared<T> {
    paths: Paths,
    options: StoreOptions,
    access: Access,
    value: Mutex<Held<T>>,
    /// The save's own state; only a save takes it, never a write or read.
    io: Mutex<Io>,
    pull: Option<Pull<T>>,
    /// The change count, whether a change is unsaved, and whether the
    /// burst since the last save began woke the save thread. A change is
    /// one atomic step on it and reads no clock, so a `touch` takes no
    /// lock; a save clears the unsaved bit with a compare-and-swap, which
    /// fails if a change came meanwhile.
    mark: Mark,
    /// The newest change count whose value the file holds.
    saved: AtomicU64,
    /// Flushes of this store waiting.
    flush_wanted: AtomicUsize,
    /// The save thread's last attempt found the value held by another
    /// thread; cleared when an attempt that got the value ends.
    busy: AtomicBool,
    /// `save_all_soon` reached the store while its value was held: the
    /// next attempt that gets the value clears it.
    soon: AtomicBool,
    /// Passes in a row that found the value held: the retry's backoff.
    busy_misses: AtomicU32,
    /// A read-only store was changed: its flush never answers Clean.
    changed_read_only: AtomicBool,
    /// The folder's lock was lost to another instance: no save writes.
    lock_lost: Arc<AtomicBool>,
    /// What this store last read or wrote of its file, which a lock file
    /// taken again compares with the file then.
    track: Arc<Mutex<Track>>,
    /// The last save's error, if it failed.
    error: Mutex<Option<SaveError>>,
    handles: AtomicUsize,
    /// The last handle dropped with a change unsaved: the save thread
    /// saves it, then closes the store.
    closing: AtomicBool,
    /// Retired: nothing saves it again. Set with the io lock held.
    closed: AtomicBool,
    /// Frees the name in the folder when the store closes.
    registration: Mutex<Option<Registration>>,
    /// The changes that woke the save thread (the first of each burst),
    /// for the tests.
    #[cfg(test)]
    wakes: AtomicU64,
}

struct Held<T> {
    value: T,
    /// A write to the value panicked part way.
    torn: Option<Torn>,
}

/// Which write to the value panicked part way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Torn {
    /// An `update`: only a `set` makes the value whole again.
    Edit,
    /// The pull: its next run re-derives what it writes.
    Pull,
}

struct Io {
    /// The next file's bytes, and the bytes last written (or found at
    /// open), with where its `data` starts (always after the envelope header,
    /// so non-zero); the two swap after a write.
    next: Vec<u8>,
    last: Vec<u8>,
    last_data: Option<NonZeroUsize>,
    pending: Pending,
    /// A change count no save is tried for until the value changes: its
    /// bytes would not load back, or the value was torn.
    blocked: Option<u64>,
    /// Failed saves in a row for the change count `failed_seq`, the last
    /// at `failed_at`.
    failures: u32,
    failed_seq: u64,
    failed_at: Tick,
    /// When the save thread first saw the newest change and the open burst.
    seen: Sightings,
}

/// When the save thread first saw a store's changes. A change reads no
/// clock, so the quiet period runs from the first look that saw the newest
/// change count, and the ceiling from the first look that saw the burst.
#[derive(Debug, Default)]
pub(crate) struct Sightings {
    /// The change count last seen unsaved, and when it was first seen.
    count: u64,
    at: Tick,
    /// When the open burst was first seen (0: not since the last save
    /// began).
    burst: Tick,
}

impl Sightings {
    /// When a store whose newest unsaved change count is `count` is due.
    /// `now` is the caller's time, read before the count; a new count or
    /// burst is stamped with `clock()`, read after it (`now` could come
    /// before the change), and that later time also decides whether the
    /// store is due now. A look that sees nothing new reads no clock.
    pub(crate) fn due(
        &mut self,
        count: u64,
        now: Tick,
        quiet: Tick,
        ceiling: Tick,
        clock: impl FnOnce() -> Tick,
    ) -> Due {
        let new_count = self.count != count || self.at == 0;
        let mut now = now;
        if new_count || self.burst == 0 {
            let seen = clock();
            if new_count {
                self.count = count;
                self.at = seen;
            }
            if self.burst == 0 {
                self.burst = seen;
            }
            now = now.max(seen);
        }
        let quiet = self.at.saturating_add(quiet);
        let ceiling = self.burst.saturating_add(ceiling);
        Due::at(quiet.min(ceiling), now)
    }

    /// A save's first step closed the burst: the next change opens a new
    /// one, timed from its own first sighting.
    pub(crate) fn close_burst(&mut self) {
        self.burst = 0;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A thread that panicked holding a lock leaves its data as far as it
    // got; the store keeps working with it (a torn value is flagged).
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The lock, unless another thread holds it.
fn try_lock<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// The stores this thread asked to open.
    static OPENS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many stores this thread has asked to open.
///
/// [`Store::open`] and [`Store::open_with_pull`], refused ones included,
/// for tests that prove a caller opens a store once. Built with the
/// `testing` feature only.
#[cfg(any(test, feature = "testing"))]
pub fn opens_on_this_thread() -> u64 {
    OPENS.with(std::cell::Cell::get)
}

/// How many times an open loads a file that another process writes
/// meanwhile before it opens the store read-only.
const LOADS: u32 = 3;

/// How long an open waits for a store of the same name whose last handle
/// dropped to finish its final save. (The tests, sharing one save thread
/// on a loaded machine, prove the wait, not its bound.)
const CLOSE_WAIT: Duration = if cfg!(test) {
    Duration::from_secs(10)
} else {
    Duration::from_millis(500)
};

impl<T: Persisted> Store<T> {
    /// Opens the store kept in `dir` (made with mode 0700 when missing) and
    /// loads its value on the calling thread, through the chain the crate
    /// docs describe.
    pub fn open(dir: &Path, options: StoreOptions) -> Result<(Self, Opened), OpenError> {
        Self::open_inner(dir, options, None)
    }

    /// As [`open`](Self::open), with a pull: the save thread runs `pull`
    /// on the value, under the store's lock, just before each save. Call
    /// [`touch`](Self::touch) when what it pulls from changes.
    pub fn open_with_pull(
        dir: &Path,
        options: StoreOptions,
        pull: Pull<T>,
    ) -> Result<(Self, Opened), OpenError> {
        Self::open_inner(dir, options, Some(pull))
    }

    fn open_inner(
        dir: &Path,
        options: StoreOptions,
        pull: Option<Pull<T>>,
    ) -> Result<(Self, Opened), OpenError> {
        #[cfg(any(test, feature = "testing"))]
        OPENS.with(|opens| opens.set(opens.get() + 1));
        check_schema::<T>()?;
        let dir = fs::make_folder(dir).map_err(OpenError::Folder)?;
        let (registration, lock, dir) = registry::register(&dir, T::NAME)
            .or_else(|held| {
                // A store of this name whose last handle dropped may still be
                // making its final save: wait for it (it gives the change up
                // if that save fails), then try once more.
                saver::await_close(&Paths::new(&held, T::NAME).main, CLOSE_WAIT);
                registry::register(&held, T::NAME)
            })
            .map_err(|_| OpenError::AlreadyOpen)?;
        // The registry's spelling of the folder, which another spelling of
        // the same folder shares.
        let mut paths = Paths::new(&dir, T::NAME);
        // What a lock file replaced and taken again is compared with: the
        // file as it was before the load, checked again after it. A file
        // written while it loaded is loaded again, so the record is the file
        // the value came from.
        let track = registration.track();
        let mut loads = 0;
        let (loaded, seen) = loop {
            let before = registry::look(&paths.main);
            let loaded = load::load::<T>(&paths, lock != Lock::Taken)?;
            loads += 1;
            match registry::after_load(&paths.main, &paths.bad, before) {
                Settled::Read(seen) => break (loaded, Some(seen)),
                Settled::Moved if loads < LOADS => {}
                Settled::Moved | Settled::SetAsideUnread => break (loaded, None),
            }
        };
        registry::saw(&track, seen.unwrap_or(Seen::Unknown));
        // Another process kept writing the file while it loaded, or its file
        // went aside unread: the value may be older than the file, so this
        // store never saves over it. (Its loads ran as a writer's: a bad
        // file of its own may already be set aside.) An unguarded store
        // (no lock) writes as before.
        let lock = if seen.is_none() && lock == Lock::Held {
            Lock::Taken
        } else {
            lock
        };
        let access = match (lock, loaded.newer) {
            (Lock::Taken, _) => Access::ReadOnly(ReadOnly::OtherInstance),
            (_, Some(version)) => Access::ReadOnly(ReadOnly::NewerFile { version }),
            (Lock::Held, None) => Access::Writer,
            (Lock::Failed(kind), None) => Access::Unlocked(kind),
        };
        let saves = !matches!(access, Access::ReadOnly(_));
        if matches!(access, Access::Unlocked(_)) {
            paths.own_temps();
        }
        if saves {
            // Left by a run killed mid-save. Only a store that writes tidies;
            // a save removes them again, so a failure here costs nothing.
            let _ = fs::remove(&paths.tmp);
            let _ = fs::remove(&paths.bak_tmp);
        }
        let mut io = Io {
            next: Vec::new(),
            last: Vec::new(),
            last_data: None,
            pending: loaded.pending,
            blocked: None,
            failures: 0,
            failed_seq: 0,
            failed_at: 0,
            seen: Sightings::default(),
        };
        if saves && loaded.opened == Opened::Loaded {
            // The file holds this value: a save of an equal one writes
            // nothing. (Its bytes may differ from these; the value does not.)
            // A `Serialize` that panics leaves no compare; the save says why.
            io.last_data = caught(|| {
                envelope::encode(
                    &loaded.value,
                    T::NAME,
                    T::VERSION,
                    0,
                    options.pretty,
                    &mut io.last,
                )
            })
            .and_then(Result::ok)
            .and_then(NonZeroUsize::new);
        }
        let shared = Arc::new(Shared {
            paths,
            options,
            access,
            value: Mutex::new(Held {
                value: loaded.value,
                torn: None,
            }),
            io: Mutex::new(io),
            pull,
            mark: Mark::new(),
            saved: AtomicU64::new(0),
            flush_wanted: AtomicUsize::new(0),
            busy: AtomicBool::new(false),
            soon: AtomicBool::new(false),
            busy_misses: AtomicU32::new(0),
            changed_read_only: AtomicBool::new(false),
            lock_lost: registration.lock_lost(),
            track,
            error: Mutex::new(None),
            handles: AtomicUsize::new(1),
            closing: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            registration: Mutex::new(Some(registration)),
            #[cfg(test)]
            wakes: AtomicU64::new(0),
        });
        if saves {
            let job: Weak<dyn Job> = Arc::downgrade(&shared) as Weak<dyn Job>;
            saver::register(job).map_err(OpenError::Thread)?;
        }
        Ok((Self { shared }, loaded.opened))
    }

    /// Calls `f` with the value, under the store's lock.
    pub fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&lock(&self.shared.value).value)
    }

    /// Replaces the value. The replaced one drops after the lock is
    /// released. A whole new value: a store an `update` tore saves again.
    pub fn set(&self, value: T) {
        let (old, wake) = {
            let mut held = lock(&self.shared.value);
            held.torn = None;
            let old = mem::replace(&mut held.value, value);
            (old, self.shared.changed())
        };
        self.wake_if(wake);
        drop(old);
    }

    /// Edits the value in place, under the store's lock. If `edit` panics,
    /// the value as it left it is never saved: the store saves nothing
    /// until a [`set`](Self::set) ([`SaveError::Interrupted`]). A later
    /// `update` builds on the half-made value, so it does not lift that.
    pub fn update(&self, edit: impl FnOnce(&mut T)) {
        let wake = {
            let mut held = lock(&self.shared.value);
            // Marked torn while `edit` runs: a panic leaves the mark.
            let before = held.torn.replace(Torn::Edit);
            edit(&mut held.value);
            held.torn = before;
            self.shared.changed()
        };
        self.wake_if(wake);
    }

    /// Marks the value changed without writing it: what the pull reads
    /// from changed, so the next save runs it. Takes no lock and reads no
    /// clock: one atomic step, and an unpark of the save thread for a
    /// burst's first change.
    /// A save that began before it saves again after.
    pub fn touch(&self) {
        let wake = self.shared.changed();
        self.wake_if(wake);
    }

    /// Sets the store's file and its `.bak` aside, as `<NAME>.json.bad` and
    /// `<NAME>.json.bak.bad` (over older ones), and starts the value over
    /// from its default, as if the store had opened on no file. For a
    /// state that must not be loaded again (it crashed the app), kept for
    /// a person to look at.
    ///
    /// Done under the folder's lock and the store's own: no save runs
    /// meanwhile, and the store knows the file is gone, so its next save
    /// writes a whole new file (with no `.bak`) even when the value equals
    /// the one set aside, and a lock file replaced later is not read as
    /// another instance's work. Only a store that holds its folder
    /// ([`Access::Writer`]) with nothing unsaved does this; otherwise
    /// nothing moves ([`AsideError`]). The `.bak` moves first, then the
    /// file, so a refusal leaves the file where the value says it is. The
    /// renames are not synced here: the folder's sync is owed to the next
    /// flush (the run's exit flush at the latest).
    ///
    /// Meant for launch, before the value is used: it holds the store's
    /// lock across the folder check and the renames, so a `read` or `set`
    /// on another thread waits for them. A `touch` does not: it marks the
    /// store, and the save after it writes the new value.
    pub fn set_aside(&self) -> Result<(), AsideError> {
        self.shared.put_away(Away::Aside)
    }

    /// As [`set_aside`](Self::set_aside), but the file and its `.bak` go
    /// to `<NAME>.json.discarded` and `<NAME>.json.bak.discarded` (over
    /// older ones), so `.bad` files set aside before stay as they are, and
    /// nothing is deleted.
    pub fn discard(&self) -> Result<(), AsideError> {
        self.shared.put_away(Away::Discard)
    }

    /// Saves the latest change now and waits for it, at most `within`
    /// (an ordering-only save is made durable too). [`Flushed::Saved`] when
    /// the file holds the value as it was at the call, made durable;
    /// [`Flushed::Clean`] when nothing was unsaved and nothing is owed;
    /// [`Flushed::Failed`] when the save failed or was refused, and, for a
    /// read-only store, [`SaveError::ReadOnly`] once it was changed (its
    /// changes are never saved); [`Flushed::TimedOut`] past `within`, and
    /// at once on the save thread. Takes no lock the value's writers take.
    pub fn flush(&self, within: Duration) -> Flushed {
        let shared = &self.shared;
        if let Access::ReadOnly(why) = shared.access {
            return if shared.changed_read_only.load(Ordering::Acquire) {
                Flushed::Failed(SaveError::ReadOnly(why))
            } else {
                Flushed::Clean
            };
        }
        let mark = shared.mark.load();
        if !mark::dirty(mark) && saver::owed(&shared.paths.dir) == Debt::None {
            return Flushed::Clean;
        }
        let deadline = Instant::now().checked_add(within);
        shared.flush_wanted.fetch_add(1, Ordering::AcqRel);
        let flushed = self.flush_wanted(mark, deadline);
        shared.flush_wanted.fetch_sub(1, Ordering::AcqRel);
        flushed
    }

    /// [`flush`](Self::flush) once its flush is marked wanted (so each pass
    /// saves the store now and settles its folder's owed syncs): `mark` is
    /// the store's mark at the call.
    fn flush_wanted(&self, mark: u64, deadline: Option<Instant>) -> Flushed {
        let shared = &self.shared;
        let saved =
            || !mark::dirty(mark) || shared.saved.load(Ordering::Acquire) >= mark::count(mark);
        loop {
            if saver::flush(saver::left(deadline), false).is_none() {
                return Flushed::TimedOut;
            }
            // Its value was held by another thread past the pass's short
            // wait: ask again while time is left.
            if saved() || !shared.busy.load(Ordering::Acquire) {
                break;
            }
        }
        if !saved() {
            return self.last_error().map_or(Flushed::TimedOut, Flushed::Failed);
        }
        self.durable(deadline)
    }

    /// The value at a flush's call is in the file: [`Flushed::Saved`] once
    /// its folder owes no sync, after one more flush pass if it does.
    fn durable(&self, deadline: Option<Instant>) -> Flushed {
        let shared = &self.shared;
        match saver::owed(&shared.paths.dir) {
            Debt::None => Flushed::Saved,
            // Its folder's sync failed: the file is in place, not durable.
            Debt::Failed(kind) => Flushed::Failed(SaveError::Io(kind)),
            // Saved by a pass that settles nothing (a timed one, while this
            // flush's pass found the value held), or owed again since: one
            // more flush pass settles the folder.
            Debt::Owed => {
                if saver::flush(saver::left(deadline), false).is_none() {
                    return Flushed::TimedOut;
                }
                match saver::owed(&shared.paths.dir) {
                    Debt::Failed(kind) => Flushed::Failed(SaveError::Io(kind)),
                    // Owed again only by a save after that pass: the value
                    // at the call is durable (its own sync settled first).
                    Debt::None | Debt::Owed => Flushed::Saved,
                }
            }
        }
    }

    /// Why the latest save failed or was refused, until a save succeeds.
    pub fn last_error(&self) -> Option<SaveError> {
        *lock(&self.shared.error)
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

    /// Saves the latest change now, on the calling thread. A read-only or
    /// unchanged store writes nothing. On an error the value stays unsaved
    /// and the previous file stays in place; once the new file has
    /// replaced it, the save counts as made even if the folder's sync then
    /// failed.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the tests are its only caller in this build")
    )]
    pub(crate) fn save_now(&self) -> io::Result<Saved> {
        if self.is_read_only() {
            return Ok(Saved::Nothing);
        }
        match self.shared.save_once(true) {
            Outcome::Clean | Outcome::Unchanged | Outcome::Busy => Ok(Saved::Nothing),
            Outcome::Saved(Written::Durable) => Ok(Saved::Durable),
            Outcome::Saved(Written::Ordered) => Ok(Saved::Ordered),
            Outcome::Saved(Written::FolderNotSynced(kind)) => Ok(Saved::FolderNotSynced(kind)),
            Outcome::Failed(SaveError::Io(kind)) => Err(kind.into()),
            Outcome::Failed(SaveError::LockLost) => Err(io::ErrorKind::WouldBlock.into()),
            Outcome::Failed(_) => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    /// The store as the save thread sees it.
    #[cfg(test)]
    pub(crate) fn job(&self) -> &dyn Job {
        &*self.shared
    }

    /// The end of a flush whose loop found the value saved: here, by a save
    /// no flush pass made (a timed pass's, while the flush's own pass found
    /// the value held).
    #[cfg(test)]
    pub(crate) fn flush_after_saved(&self) -> Flushed {
        self.shared.flush_wanted.fetch_add(1, Ordering::AcqRel);
        let flushed = self.durable(None);
        self.shared.flush_wanted.fetch_sub(1, Ordering::AcqRel);
        flushed
    }

    /// Wakes the save thread for a change that made the store unsaved.
    fn wake_if(&self, wake: bool) {
        if wake {
            #[cfg(test)]
            self.shared.wakes.fetch_add(1, Ordering::Relaxed);
            saver::wake();
        }
    }

    /// How many of its changes woke the save thread.
    #[cfg(test)]
    pub(crate) fn wakes(&self) -> u64 {
        self.shared.wakes.load(Ordering::Relaxed)
    }

    /// Forgets the store as a killed process would: no save, the name freed.
    #[cfg(test)]
    pub(crate) fn abandon(self) {
        self.shared.handles.fetch_sub(1, Ordering::AcqRel);
        self.shared.finish(&mut lock(&self.shared.io), None);
        mem::forget(self);
    }
}

impl<T: Persisted> Shared<T> {
    /// Notes a change (under the value lock for a `set` or `update`, with
    /// none for a `touch`): the count goes up and the store is unsaved.
    /// `true` when this is the first change since the last save began,
    /// which wakes the save thread (once per burst).
    fn changed(&self) -> bool {
        if let Access::ReadOnly(why) = self.access {
            // Never saved: its flush, and every flush_all, say so from now.
            if !self.changed_read_only.swap(true, Ordering::AcqRel) {
                saver::read_only_changed(why);
            }
            return false;
        }
        // No clock read: the save thread times the change when it sees it.
        let change = self.mark.change(&DIRTY_STORES);
        // A saved store has no open burst: its first change always wakes.
        debug_assert!(!change.was_clean || change.opened);
        change.opened
    }

    /// Clears the unsaved bit if no change came since the change count
    /// `seq` (whose value the file now holds).
    fn settle(&self, seq: u64) {
        self.saved.fetch_max(seq, Ordering::AcqRel);
        self.mark.settle(seq, &DIRTY_STORES);
    }

    fn set_error(&self, error: Option<SaveError>) {
        *lock(&self.error) = error;
    }

    /// [`Store::set_aside`] and [`Store::discard`]: the io lock, then the
    /// value's, as a save takes them.
    fn put_away(&self, away: Away) -> Result<(), AsideError> {
        if self.access != Access::Writer {
            return Err(AsideError::NotHeld(self.access));
        }
        // Made before the locks: a `Default` is the app's code.
        let fresh = T::default();
        let mut io = lock(&self.io);
        let mut held = lock(&self.value);
        if mark::dirty(self.mark.load()) {
            return Err(AsideError::Unsaved);
        }
        let lost = |error| match error {
            SaveError::Io(kind) => AsideError::Io(kind),
            _ => AsideError::LockLost,
        };
        registry::check_lock(&self.paths.dir).map_err(lost)?;
        // As a save: until the file it leaves is recorded, a relock leaves
        // this store out; then the record is "no file" once it is gone.
        let saving = Saving::begin(&self.track, &self.paths.main);
        if self.lock_lost.load(Ordering::Acquire) {
            saving.finish(false);
            return Err(AsideError::LockLost);
        }
        let paths = &self.paths;
        let discarded;
        let (main_to, bak_to) = match away {
            Away::Aside => (&paths.bad, &paths.bak_bad),
            Away::Discard => {
                discarded = paths.discarded();
                (&discarded.0, &discarded.1)
            }
        };
        let gone = |file: &Path, to: &Path| match fs::rename(file, to) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(AsideError::Io(e.kind())),
            _ => Ok(()),
        };
        // The `.bak` first: a refusal of either leaves the file, and so
        // the value and what the store knows of the file, as they were.
        let moved = gone(&paths.bak, bak_to).and_then(|()| gone(&paths.main, main_to));
        if moved.is_ok() {
            // The file is gone: no save may be skipped as equal to it, and
            // what the load left pending was about it or its `.bak`. The
            // renames' folder sync is owed to the next flush.
            io.last_data = None;
            io.pending = Pending::default();
            saver::owe(&paths.dir, None);
        }
        // Records the file gone (or, if it could not be moved, as it was).
        saving.finish(false);
        moved?;
        let old = mem::replace(&mut held.value, fresh);
        held.torn = None;
        io.blocked = None;
        io.failures = 0;
        io.failed_seq = 0;
        io.failed_at = 0;
        // Under the io lock, as a save sets it: a save's error cannot land
        // between this and the reset above.
        self.set_error(None);
        drop(held);
        drop(io);
        drop(old);
        Ok(())
    }

    /// No save is tried for `seq` until the value changes.
    fn block(&self, io: &mut Io, seq: u64, error: SaveError) -> Outcome {
        io.blocked = Some(seq);
        self.set_error(Some(error));
        Outcome::Failed(error)
    }

    /// A save of `seq` failed: tried again after 5 s, then 30 s (a new
    /// change starts its own retries).
    fn fail(&self, io: &mut Io, seq: u64, error: SaveError) -> Outcome {
        io.failures = if io.failed_seq == seq && io.failures > 0 {
            io.failures + 1
        } else {
            1
        };
        io.failed_seq = seq;
        io.failed_at = saver::now();
        self.set_error(Some(error));
        Outcome::Failed(error)
    }

    /// One save, on the calling thread: the snapshot under the value lock,
    /// then the compare, the parse-back and the write outside it. `wait`:
    /// block for the value's lock; else [`Outcome::Busy`] while another
    /// thread holds it.
    fn save_once(&self, wait: bool) -> Outcome {
        let mut io = lock(&self.io);
        let io = &mut *io;
        // Closed while this save waited for the lock: its name may already
        // belong to a new store.
        if self.closed.load(Ordering::Acquire) {
            return Outcome::Clean;
        }
        // Every attempt that gets the value clears the busy mark when it
        // ends (also by a panic), so "not busy" means tried and done. Made
        // only once the value is got: a miss leaves the mark set throughout.
        let _ends: AttemptEnds<'_>;
        let (seq, data) = {
            let mut held = if wait {
                lock(&self.value)
            } else if let Some(held) = try_lock(&self.value) {
                held
            } else {
                self.busy.store(true, Ordering::Release);
                return Outcome::Busy;
            };
            _ends = AttemptEnds(&self.busy);
            self.soon.store(false, Ordering::Relaxed);
            self.busy_misses.store(0, Ordering::Relaxed);
            // A change from here on starts the next burst and wakes the
            // thread, a save refused below included.
            let Some(seq) = self.mark.begin_save() else {
                return Outcome::Clean;
            };
            io.seen.close_burst();
            if held.torn == Some(Torn::Edit) {
                return self.block(io, seq, SaveError::Interrupted);
            }
            // Lost to another instance for the rest of the run: refused
            // before any work, and tried again only when the value changes.
            if self.lock_lost.load(Ordering::Acquire) {
                return self.block(io, seq, SaveError::LockLost);
            }
            if let Some(pull) = &self.pull {
                held.torn = Some(Torn::Pull);
                if caught(|| pull(&mut held.value)).is_none() {
                    return self.block(io, seq, SaveError::Interrupted);
                }
                held.torn = None;
            }
            let encoded = caught(|| {
                envelope::encode(
                    &held.value,
                    T::NAME,
                    T::VERSION,
                    unix_now(),
                    self.options.pretty,
                    &mut io.next,
                )
            });
            match encoded {
                Some(Ok(data)) => (seq, data),
                _ => return self.block(io, seq, SaveError::WouldNotLoad),
            }
        };
        // The file's `written_unix` is no change: only `data` is compared.
        if io
            .last_data
            .is_some_and(|last| io.next[data..] == io.last[last.get()..])
        {
            io.blocked = None;
            self.set_error(None);
            self.settle(seq);
            return Outcome::Unchanged;
        }
        // Verify before replacing: bytes that would not load never reach
        // the file, or the next save would make them the `.bak` too.
        let loads = caught(|| {
            matches!(
                envelope::decode::<T>(&io.next, T::NAME, T::VERSION),
                Ok(Decoded::Current(_))
            )
        });
        if loads != Some(true) {
            return self.block(io, seq, SaveError::WouldNotLoad);
        }
        if self.access == Access::Writer
            && let Err(error) = registry::check_lock(&self.paths.dir)
        {
            return if error == SaveError::LockLost {
                self.block(io, seq, error)
            } else {
                self.fail(io, seq, error)
            };
        }
        // From here until the file it leaves is recorded, a lock taken again
        // by another store's save leaves this file out of its compare; one
        // taken again before this mark is seen here.
        let saving = Saving::begin(&self.track, &self.paths.main);
        if self.lock_lost.load(Ordering::Acquire) {
            saving.finish(false);
            return self.block(io, seq, SaveError::LockLost);
        }
        let saved = write::save(
            &self.paths,
            &mut io.pending,
            &io.next,
            self.options.durability,
        );
        saving.finish(saved.is_ok());
        match saved {
            Ok(replaced) => {
                mem::swap(&mut io.next, &mut io.last);
                io.last_data = NonZeroUsize::new(data);
                io.blocked = None;
                io.failures = 0;
                let written = match replaced {
                    Replaced::Durable => Written::Durable,
                    Replaced::Ordered => {
                        saver::owe(&self.paths.dir, Some(&self.paths.main));
                        Written::Ordered
                    }
                    // The file is in place: the change is saved, and the
                    // folder's sync is owed to the next flush.
                    Replaced::FolderNotSynced(e) => {
                        saver::owe(&self.paths.dir, None);
                        Written::FolderNotSynced(e.kind())
                    }
                };
                self.set_error(None);
                self.settle(seq);
                Outcome::Saved(written)
            }
            Err(e) => self.fail(io, seq, SaveError::Io(e.kind())),
        }
    }

    /// The last handle dropped. A store with nothing unsaved closes here
    /// and now (no file work); one with a change unsaved, or a save under
    /// way, goes to the save thread, which saves it and then closes it.
    fn release(this: &Arc<Self>) {
        if matches!(this.access, Access::ReadOnly(_)) {
            this.finish(&mut lock(&this.io), None);
            return;
        }
        if let Some(mut io) = try_lock(&this.io)
            && !mark::dirty(this.mark.load())
        {
            this.finish(&mut io, None);
            return;
        }
        this.closing.store(true, Ordering::Release);
        saver::close_later(Arc::clone(this) as Arc<dyn Job>);
    }

    /// Retires the store and frees its name; a change still unsaved is
    /// given up. `lost`: why, when the close gives one up; it is listed for
    /// the next flush of every store first, before the store leaves the
    /// count of unsaved stores, which that flush reads before the list.
    /// `_io`: the io lock, held, so no save is under way.
    fn finish(&self, _io: &mut Io, lost: Option<SaveError>) {
        if let Some(error) = lost {
            saver::lose(&self.paths.main, error);
        }
        self.closed.store(true, Ordering::Release);
        // The tests read the list right before the retire: nothing may
        // list the loss between the two.
        #[cfg(test)]
        let listed = saver::lost(&self.paths.main).is_some();
        let left = self.mark.retire(&DIRTY_STORES);
        #[cfg(test)]
        saver::note_left(&self.paths.main, left, listed);
        #[cfg(not(test))]
        let _ = left;
        drop(lock(&self.registration).take());
    }
}

/// Clears a store's busy mark when dropped: the attempt that got the value
/// has ended.
struct AttemptEnds<'a>(&'a AtomicBool);

impl Drop for AttemptEnds<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl<T: Persisted> Job for Shared<T> {
    fn due(&self, now: Tick, mode: Mode) -> Due {
        // A clean or closed store is idle without the lock.
        if self.closed.load(Ordering::Acquire) || !mark::dirty(self.mark.load()) {
            return Due::Idle;
        }
        let mut io = lock(&self.io);
        // Again under the lock: a save may have ended while this look
        // waited for it, and a look stamps what it sees.
        if self.closed.load(Ordering::Acquire) {
            return Due::Idle;
        }
        let mark = self.mark.load();
        if !mark::dirty(mark) {
            return Due::Idle;
        }
        let seq = mark::count(mark);
        // No handle is left to change a closing store: it saves at once.
        let closing = self.closing.load(Ordering::Acquire);
        let urgent = mode.flush_all || (mode.flushing && (closing || self.wants_flush()));
        if io.blocked == Some(seq) {
            return Due::Idle;
        }
        if io.failures > 0 && io.failed_seq == seq {
            if urgent {
                return Due::Now;
            }
            // Retried after 5 s, then 30 s; then only a change or a flush
            // tries again, so a full disk does not wake an idle app.
            let wait = match io.failures {
                1 => Duration::from_secs(5),
                2 => Duration::from_secs(30),
                _ => return Due::Idle,
            };
            return Due::at(io.failed_at.saturating_add(saver::ticks(wait)), now);
        }
        if urgent || closing || mode.soon || self.soon.load(Ordering::Relaxed) {
            return Due::Now;
        }
        // A change reads no clock: the look times what it sees.
        io.seen.due(
            seq,
            now,
            saver::ticks(self.options.quiet),
            saver::ticks(self.options.ceiling),
            saver::now,
        )
    }

    fn save(&self) -> Outcome {
        match caught(|| self.save_once(false)) {
            Some(outcome) => outcome,
            // A bug (the app's own code runs under its own guard): backed
            // off as a failed write is, so the thread does not spin on it.
            // The count is taken by a save's first step, which also closes
            // the burst, so the next change wakes the thread to lift the
            // back-off (a change may have opened a burst since the step the
            // panic cut short).
            None => {
                let mut io = lock(&self.io);
                let Some(seq) = self.mark.begin_save() else {
                    return Outcome::Clean;
                };
                io.seen.close_burst();
                self.fail(&mut io, seq, SaveError::Interrupted)
            }
        }
    }

    fn dir(&self) -> &Path {
        &self.paths.dir
    }

    fn file(&self) -> &Path {
        &self.paths.main
    }

    fn wants_flush(&self) -> bool {
        self.flush_wanted.load(Ordering::Acquire) > 0
    }

    fn carry_soon(&self) {
        self.soon.store(true, Ordering::Relaxed);
    }

    fn backoff(&self) -> Duration {
        let misses = self.busy_misses.fetch_add(1, Ordering::Relaxed);
        let longest = self.options.ceiling.max(saver::BUSY_FLOOR);
        saver::BUSY_FIRST
            .saturating_mul(1_u32.checked_shl(misses).unwrap_or(u32::MAX))
            .min(longest)
    }

    fn unsaved(&self) -> Option<SaveError> {
        if self.closed.load(Ordering::Acquire) || !mark::dirty(self.mark.load()) {
            return None;
        }
        *lock(&self.error)
    }

    fn try_close(&self, give_up: bool) -> Closed {
        let mut io = lock(&self.io);
        if self.closed.load(Ordering::Acquire) {
            return Closed::Yes;
        }
        let mark = self.mark.load();
        if !mark::dirty(mark) {
            self.finish(&mut io, None);
            return Closed::Yes;
        }
        // Refused for good (no handle is left to change the value), or an
        // open of the same name is waiting and this pass's save failed.
        if give_up || io.blocked == Some(mark::count(mark)) {
            let error = self
                .last_error()
                .unwrap_or(SaveError::Io(io::ErrorKind::Other));
            self.finish(&mut io, Some(error));
            return Closed::Yes;
        }
        Closed::No
    }
}

impl<T> Shared<T> {
    fn last_error(&self) -> Option<SaveError> {
        *lock(&self.error)
    }
}

/// What a save on the calling thread did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Saved {
    /// Nothing to write: unchanged, or read-only.
    Nothing,
    /// The new file replaced the old one and is on the drive.
    Durable,
    /// The new file replaced the old one in order; a flush makes it durable.
    Ordered,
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
