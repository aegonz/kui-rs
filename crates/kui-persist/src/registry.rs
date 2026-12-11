//! The process's folders: each one's lock, taken once, and its open names.

use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use crate::SaveError;
use crate::fs::{self, DataId, FileId};
use crate::write;

/// The lock file each folder's first store takes.
pub(crate) const LOCK_FILE: &str = ".kui-persist.lock";

/// What the first open in a folder found when it took the folder's lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lock {
    /// This process holds the lock.
    Held,
    /// Another holder has it: a second instance of the program (also once
    /// this process lost the lock to one, for the rest of the run).
    Taken,
    /// The lock could not be taken for another reason (a volume with no
    /// file locks): the folder is written unguarded.
    Failed(io::ErrorKind),
}

struct Folder {
    path: PathBuf,
    lock: Lock,
    /// Held while the process runs: closing it would drop the lock.
    file: Option<Arc<File>>,
    /// The lock file's identity when this process took its lock.
    id: Option<FileId>,
    /// Set, for good, when another instance took a replaced lock file, or
    /// wrote the folder's files while it held one: every store of the
    /// folder reads it before a save.
    lost: Arc<AtomicBool>,
    /// A relock of this folder is under way, with the registry unlocked
    /// ([`relock`]): a save or an open that finds the lock file replaced
    /// meanwhile waits for its answer.
    relocking: bool,
    names: Vec<Name>,
}

/// A name open in a folder, its file, and what its store last saw of it.
struct Name {
    name: &'static str,
    /// `<NAME>.json` in the folder's registered spelling.
    main: PathBuf,
    track: Arc<Mutex<Track>>,
}

/// What a store last read or wrote of its file `<NAME>.json`: a lock file
/// replaced and taken again compares it with the file now.
#[derive(Debug)]
pub(crate) struct Track {
    seen: Seen,
    /// The store's open, or a save of its own, is under way: it records the
    /// file once that is done, and a compare meanwhile leaves it out (a save
    /// checked the lock before it began).
    busy: bool,
    /// Counts the records: a relock that read the file before a record and
    /// compares after it leaves the store out, as it would a busy one.
    count: u64,
}

/// A store's file as its store last saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    /// Not read yet, or it could not be read, or it changed while the open
    /// loaded it: a compare counts it changed.
    Unknown,
    /// There was no file.
    Absent,
    File(DataId),
    /// The platform gives files no identity: nothing to compare, so a
    /// compare counts it unchanged. Not met today: without identities the
    /// lock file is never found replaced ([`still_ours`]), so no compare
    /// runs.
    NoId,
}

impl Seen {
    fn of(read: io::Result<Option<DataId>>) -> Self {
        match read {
            Ok(Some(id)) => Self::File(id),
            Ok(None) => Self::NoId,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::Absent,
            Err(_) => Self::Unknown,
        }
    }
}

/// The store's file `main` as it is now, read before an open loads it.
pub(crate) fn look(main: &Path) -> Seen {
    Seen::of(fs::data_id(main))
}

fn track(track: &Mutex<Track>) -> MutexGuard<'_, Track> {
    track.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What an open's load left at the store's file.
pub(crate) enum Settled {
    /// The file the load read (or none): the record to keep.
    Read(Seen),
    /// Another file was written while the load ran, or the file could not
    /// be read after it: which one the load read is not known. Load again.
    Moved,
    /// The file the load read is gone, and what is at the bad file's place
    /// is not it: the load set aside (it renames by name) another process's
    /// file, unread, or the file vanished and nothing tells whether the
    /// load set it aside.
    SetAsideUnread,
}

/// The store's file `main` once an open's load ended, against `before`
/// (read before the load); `bad` is where the load sets a bad file aside.
/// (Read through the seam, so a test can hold an open between its load and
/// this read.)
pub(crate) fn after_load(main: &Path, bad: &Path, before: Seen) -> Settled {
    let after = Seen::of(fs::data_id_at(main));
    match after {
        Seen::Unknown => Settled::Moved,
        _ if after == before => Settled::Read(after),
        Seen::Absent if matches!(before, Seen::File(_)) => {
            if Seen::of(fs::data_id(bad)) == before {
                Settled::Read(Seen::Absent)
            } else {
                Settled::SetAsideUnread
            }
        }
        _ => Settled::Moved,
    }
}

/// Records `seen` as the file the store's open loaded, and ends the open's
/// busy mark.
pub(crate) fn saw(tracked: &Mutex<Track>, seen: Seen) {
    let mut tracked = track(tracked);
    tracked.record(seen);
    tracked.busy = false;
}

impl Track {
    fn record(&mut self, seen: Seen) {
        self.seen = seen;
        self.count = self.count.wrapping_add(1);
    }
}

/// A save of the store's own under way: from just before it writes until it
/// records the file it left. A save that did not replace the file (it
/// failed, or panicked) keeps the record it had, or records the file gone:
/// it never takes up a file it did not write, which another instance may
/// have written meanwhile. (One that panics after its rename is then
/// counted changed: the safe side.)
pub(crate) struct Saving<'a> {
    tracked: &'a Mutex<Track>,
    main: &'a Path,
    replaced: bool,
}

impl<'a> Saving<'a> {
    pub(crate) fn begin(tracked: &'a Mutex<Track>, main: &'a Path) -> Self {
        track(tracked).busy = true;
        Self {
            tracked,
            main,
            replaced: false,
        }
    }

    /// Ends the save: `replaced` when its file replaced the store's.
    pub(crate) fn finish(mut self, replaced: bool) {
        self.replaced = replaced;
    }
}

impl Drop for Saving<'_> {
    fn drop(&mut self) {
        let now = Seen::of(fs::data_id(self.main));
        let mut tracked = track(self.tracked);
        if self.replaced || now == Seen::Absent {
            tracked.record(now);
        }
        tracked.busy = false;
    }
}

static FOLDERS: Mutex<Vec<Folder>> = Mutex::new(Vec::new());

/// Woken when a relock ends ([`Folder::relocking`]).
static RELOCKED: Condvar = Condvar::new();

fn folders() -> MutexGuard<'static, Vec<Folder>> {
    FOLDERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A name registered in a folder; dropping it frees the name.
pub(crate) struct Registration {
    folder: PathBuf,
    name: &'static str,
    lost: Arc<AtomicBool>,
    track: Arc<Mutex<Track>>,
}

impl Registration {
    /// The folder's "lock lost" flag, which a save reads without the
    /// registry's lock.
    pub(crate) fn lock_lost(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.lost)
    }

    /// What the store last saw of its file, which it records without the
    /// registry's lock.
    pub(crate) fn track(&self) -> Arc<Mutex<Track>> {
        Arc::clone(&self.track)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut folders = folders();
        if let Some(folder) = folders.iter_mut().find(|f| f.path == self.folder) {
            folder.names.retain(|n| n.name != self.name);
        }
    }
}

/// Registers `name` in the canonical folder `folder`, taking the folder's
/// lock on its first registration, and answers with the folder's spelling
/// to use: a folder this process already has under another canonical
/// spelling (a macOS firmlink: the same folder again under
/// `/System/Volumes/Data`) is that entry, with its lock and names. `Err`,
/// with that spelling, when the name is already open there.
pub(crate) fn register(
    folder: &Path,
    name: &'static str,
) -> Result<(Registration, Lock, PathBuf), PathBuf> {
    // The folder's lock identity this open found still its lock file's, read
    // with the registry unlocked.
    let mut checked: Option<Option<FileId>> = None;
    // The registry's spelling once found, so a later turn takes `find`'s
    // quick path.
    let mut spelling = folder.to_path_buf();
    loop {
        let (mut folders, found) = find(folders(), &spelling);
        let index = match found {
            Some(index) => index,
            None => {
                let (lock, held) = take_lock(&spelling.join(LOCK_FILE));
                let (file, id) = held.map_or((None, None), |(file, id)| (Some(Arc::new(file)), id));
                // Just taken: nothing to check.
                checked = Some(id);
                folders.push(Folder {
                    path: spelling.clone(),
                    lock,
                    file,
                    id,
                    lost: Arc::new(AtomicBool::new(false)),
                    relocking: false,
                    names: Vec::new(),
                });
                folders.len() - 1
            }
        };
        let entry = &mut folders[index];
        spelling.clone_from(&entry.path);
        // A relock under way answers first: a name is in its compare, or
        // registered after it (it would otherwise miss a file another
        // instance wrote before this open loaded it).
        if entry.relocking {
            drop(
                RELOCKED
                    .wait(folders)
                    .unwrap_or_else(PoisonError::into_inner),
            );
            continue;
        }
        // Most Mac volumes ignore case: `Prefs` and `prefs` are one file.
        if entry
            .names
            .iter()
            .any(|n| n.name.eq_ignore_ascii_case(name))
        {
            return Err(entry.path.clone());
        }
        // A later store checks the folder's lock file first, as a save does,
        // with the registry unlocked; a replaced one is locked again, and if
        // another instance holds it or wrote meanwhile, the store opens as
        // that instance's second would. Then the registry is asked again.
        if entry.lock == Lock::Held && checked != Some(entry.id) {
            let (path, held, file) = (entry.path.clone(), entry.id, entry.file.clone());
            drop(folders);
            checked = if still_ours(&path.join(LOCK_FILE), held, file.as_deref()) {
                Some(held)
            } else {
                match relock(&path, held) {
                    // Not locked again (no lock file could be made): the
                    // folder keeps its lock as it is, as for a save, and a
                    // second check would only fail again.
                    Err(SaveError::Io(_)) => Some(held),
                    _ => None,
                }
            };
            continue;
        }
        return Ok(add(entry, name));
    }
}

/// Adds `name` to the folder `entry`, its open checked.
fn add(entry: &mut Folder, name: &'static str) -> (Registration, Lock, PathBuf) {
    // Busy until its open records what it loaded.
    let tracked = Arc::new(Mutex::new(Track {
        seen: Seen::Unknown,
        busy: true,
        count: 0,
    }));
    entry.names.push(Name {
        name,
        main: write::main_path(&entry.path, name),
        track: Arc::clone(&tracked),
    });
    (
        Registration {
            folder: entry.path.clone(),
            name,
            lost: Arc::clone(&entry.lost),
            track: tracked,
        },
        entry.lock,
        entry.path.clone(),
    )
}

/// The entry for `folder`: its own spelling, or another spelling of the
/// same directory by device and inode. The identities are read with the
/// registry unlocked, so a drop on another thread never waits on these
/// reads (a stale entry's folder may sit on a volume that went away; a new
/// folder's lock file is still opened under the lock, at its first
/// registration), and
/// each is read now, never kept: a removed folder whose inode a new one
/// reuses no longer reads as the old entry's. Only an open whose spelling
/// the registry does not hold reads them (the first open in any folder, or
/// a second spelling): its own folder's once, and each entry's once.
/// Entries are only ever pushed, so an index stays good across the
/// unlocked reads, and an entry pushed meanwhile is compared too. An
/// identity that cannot be read matches nothing (the folder then gets an
/// entry of its own). Answers with the registry locked.
fn find(
    mut folders: MutexGuard<'static, Vec<Folder>>,
    folder: &Path,
) -> (MutexGuard<'static, Vec<Folder>>, Option<usize>) {
    let mut id = None;
    let mut compared = 0;
    loop {
        if let Some(index) = folders.iter().position(|f| f.path == folder) {
            return (folders, Some(index));
        }
        if compared == folders.len() {
            return (folders, None);
        }
        let start = compared;
        let fresh: Vec<PathBuf> = folders[start..].iter().map(|f| f.path.clone()).collect();
        compared = folders.len();
        drop(folders);
        let Some(own) = *id.get_or_insert_with(|| fs::folder_id(folder)) else {
            // Nothing to match by: only the spelling itself can be found.
            folders = self::folders();
            let index = folders.iter().position(|f| f.path == folder);
            return (folders, index);
        };
        let matched = fresh
            .iter()
            .position(|path| fs::folder_id(path) == Some(own));
        folders = self::folders();
        if let Some(k) = matched {
            return (folders, Some(start + k));
        }
    }
}

/// Checks, before a save, that the folder's lock still guards it: that the
/// file at the lock file's name is the one this process locked. A lock file
/// removed or replaced (a cleaner, or the folder made anew) is locked again;
/// if another instance holds the new one, or held it and wrote a file of a
/// store open here, [`SaveError::LockLost`], for the rest of the run (that
/// instance may write the folder's files, and none is read again). The file
/// system is asked outside the registry's lock, which opens and closes on
/// other threads take, a relock's reads included ([`relock`]).
pub(crate) fn check_lock(folder: &Path) -> Result<(), SaveError> {
    let (path, held, file) = {
        let folders = folders();
        match folders.iter().find(|f| f.path == folder) {
            Some(entry) if entry.lock == Lock::Held => {
                (entry.path.join(LOCK_FILE), entry.id, entry.file.clone())
            }
            Some(entry) if entry.lost.load(Ordering::Acquire) => return Err(SaveError::LockLost),
            _ => return Ok(()),
        }
    };
    if still_ours(&path, held, file.as_deref()) {
        return Ok(());
    }
    relock(folder, held)
}

/// A store's file as a relock read it, with the registry unlocked.
struct Read {
    track: Arc<Mutex<Track>>,
    /// The store's record count before the read: a record made since (its
    /// open, or a save of its own, ran meanwhile) leaves it out.
    count: u64,
    now: Seen,
}

/// Locks the removed or replaced lock file of `folder` again, unless it was
/// locked again since `held` was read, and answers whether the folder stays
/// this process's ([`install`]). The new lock is taken and the stores' files
/// are read with the registry unlocked, so a volume that hangs holds up only
/// what waits on this folder: a save here that finds the lock file replaced
/// meanwhile, and any open here, wait for the answer (a save would otherwise
/// meet this process's own fresh lock as another instance's). Opens and
/// closes in other folders go on, and so do their saves unless the one save
/// thread is itself waiting here. The files are read after the new lock is
/// taken: no other instance writes after that.
fn relock(folder: &Path, held: Option<FileId>) -> Result<(), SaveError> {
    let names: Vec<(PathBuf, Arc<Mutex<Track>>)> = {
        let mut folders = folders();
        loop {
            // Entries are only ever pushed: a folder found once stays.
            let Some(entry) = folders.iter_mut().find(|f| f.path == folder) else {
                return Ok(());
            };
            // Lost meanwhile (an open found it so): never locked again.
            if entry.lost.load(Ordering::Acquire) {
                return Err(SaveError::LockLost);
            }
            if entry.relocking {
                folders = RELOCKED
                    .wait(folders)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            // Locked again by another save or open meanwhile: its answer
            // stands.
            if entry.id != held {
                return Ok(());
            }
            entry.relocking = true;
            break entry
                .names
                .iter()
                .map(|n| (n.main.clone(), Arc::clone(&n.track)))
                .collect();
        }
    };
    let mut ending = Ending {
        folder,
        cleared: false,
    };
    let taken = take_lock(&folder.join(LOCK_FILE));
    let reads: Vec<Read> = if matches!(taken, (Lock::Held, Some(_))) {
        names
            .into_iter()
            .map(|(main, tracked)| {
                let count = track(&tracked).count;
                let now = Seen::of(fs::data_id_at(&main));
                Read {
                    track: tracked,
                    count,
                    now,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let answer = match folders().iter_mut().find(|f| f.path == folder) {
        Some(entry) => {
            entry.relocking = false;
            install(entry, taken, &reads)
        }
        None => Ok(()),
    };
    ending.cleared = true;
    drop(ending);
    answer
}

/// Ends a relock, even one that unwinds (a read that panicked): the folder
/// is no longer relocking, and the saves and opens waiting for it are woken.
struct Ending<'a> {
    folder: &'a Path,
    /// The install already cleared the mark, in its own critical section.
    cleared: bool,
}

impl Drop for Ending<'_> {
    fn drop(&mut self) {
        if !self.cleared
            && let Some(entry) = folders().iter_mut().find(|f| f.path == self.folder)
        {
            entry.relocking = false;
        }
        RELOCKED.notify_all();
    }
}

/// Whether the file at the lock file's name `path` is the one this process
/// locked (`held`, its identity then; `file`, the file itself).
fn still_ours(path: &Path, held: Option<FileId>, file: Option<&File>) -> bool {
    // No identities here (not Unix): nothing to compare.
    let Some(held) = held else {
        return true;
    };
    match fs::file_id_at(path) {
        Ok(Some(now)) if now == held => true,
        Ok(None) => true,
        // Removed.
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        // Unreadable is no sign of another instance, and locking the same
        // file again would collide with this process's own lock.
        Err(_) => true,
        // Another number: asked of the held file itself again before the
        // answer is no, for a volume whose numbers are not stable. (One that
        // gives the held file its old number and the name a new one still
        // reads as replaced; identities cannot settle that.)
        Ok(Some(now)) => file.and_then(|f| fs::file_id(f).ok().flatten()) == Some(now),
    }
}

/// Puts a lock taken again in the folder's place. One another instance
/// holds is lost for good: the folder is that instance's from now on. So is
/// one this process could take again if, meanwhile, a file of a store open
/// here is not the one that store last read or wrote, or cannot be read:
/// another instance held the replaced lock and wrote, and a save now would
/// write over its change without having read it. If no such file changed,
/// the other instance wrote nothing, and the folder stays this process's.
/// The files were read in `reads`, with the registry unlocked; a store
/// opened since, or whose record changed since its read, is left out, as a
/// busy one is.
fn install(
    entry: &mut Folder,
    taken: (Lock, Option<(File, Option<FileId>)>),
    reads: &[Read],
) -> Result<(), SaveError> {
    match taken {
        (Lock::Held, Some((file, id))) => {
            // Held until the folder is marked lost: a save that starts
            // meanwhile then finds it lost before it writes.
            let tracks: Vec<MutexGuard<'_, Track>> =
                entry.names.iter().map(|name| track(&name.track)).collect();
            let written = entry.names.iter().zip(&tracks).any(|(name, tracked)| {
                !tracked.busy
                    && reads
                        .iter()
                        .find(|read| Arc::ptr_eq(&read.track, &name.track))
                        .is_some_and(|read| {
                            read.count == tracked.count && changed(read.now, tracked.seen)
                        })
            });
            if written {
                // Marked lost before the records are let go. The new lock is
                // let go with `file`: this process writes here no more.
                entry.lost.store(true, Ordering::Release);
                drop(tracks);
                lose(entry);
                return Err(SaveError::LockLost);
            }
            drop(tracks);
            entry.file = Some(Arc::new(file));
            entry.id = id;
            Ok(())
        }
        (Lock::Taken, _) => {
            lose(entry);
            Err(SaveError::LockLost)
        }
        (Lock::Failed(kind), _) => Err(SaveError::Io(kind)),
        // `take_lock` gives `Held` only with its file.
        (Lock::Held, None) => Err(SaveError::Io(io::ErrorKind::Other)),
    }
}

/// Marks the folder lost for good, and lets the old lock file go (it was
/// removed or replaced).
fn lose(entry: &mut Folder) {
    entry.lock = Lock::Taken;
    entry.lost.store(true, Ordering::Release);
    entry.file = None;
    entry.id = None;
}

/// Whether a store's file read as `now` is not the one its store last saw:
/// another identity, there or gone since, or one that could not be read or
/// was not known (counted as changed: nothing tells it is not).
fn changed(now: Seen, seen: Seen) -> bool {
    now == Seen::Unknown || now != seen
}

/// Opens the lock file at `path` and takes its exclusive lock without
/// waiting. The file is kept open while the lock is held.
fn take_lock(path: &Path) -> (Lock, Option<(File, Option<FileId>)>) {
    let file = match fs::open_lock_file(path) {
        Ok(file) => file,
        Err(e) => return (Lock::Failed(e.kind()), None),
    };
    match lock_outcome(fs::try_lock(&file, path)) {
        Lock::Held => {
            let id = fs::file_id(&file).ok().flatten();
            (Lock::Held, Some((file, id)))
        }
        other => (other, None),
    }
}

/// What a `try_lock` answer means: another holder ("would block"), or any
/// other error, which a volume with no file locks gives.
pub(crate) fn lock_outcome(locked: Result<(), TryLockError>) -> Lock {
    match locked {
        Ok(()) => Lock::Held,
        Err(TryLockError::WouldBlock) => Lock::Taken,
        Err(TryLockError::Error(e)) => Lock::Failed(e.kind()),
    }
}
