//! The process's folders: each one's lock, taken once, and its open names.

use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::SaveError;
use crate::fs::{self, DataId, FileId};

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
    names: Vec<Name>,
}

/// A name open in a folder, and what its store last saw of its file.
struct Name {
    name: &'static str,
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
}

/// A store's file as its store last saw it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// Not read yet, or it could not be read.
    #[default]
    Unknown,
    /// There was no file.
    Absent,
    File(DataId),
}

impl Seen {
    fn of(read: io::Result<Option<DataId>>) -> Self {
        match read {
            Ok(Some(id)) => Self::File(id),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::Absent,
            _ => Self::Unknown,
        }
    }
}

fn track(track: &Mutex<Track>) -> MutexGuard<'_, Track> {
    track.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Records the store's file `main` as its store sees it now, once its open
/// has loaded it.
pub(crate) fn saw(tracked: &Mutex<Track>, main: &Path) {
    let seen = Seen::of(fs::data_id(main));
    let mut tracked = track(tracked);
    tracked.seen = seen;
    tracked.busy = false;
}

/// A save of the store's own under way: from just before it writes until it
/// records the file it left, even if it fails or panics.
pub(crate) struct Saving<'a> {
    tracked: &'a Mutex<Track>,
    main: &'a Path,
}

impl<'a> Saving<'a> {
    pub(crate) fn begin(tracked: &'a Mutex<Track>, main: &'a Path) -> Self {
        track(tracked).busy = true;
        Self { tracked, main }
    }
}

impl Drop for Saving<'_> {
    fn drop(&mut self) {
        let seen = Seen::of(fs::data_id(self.main));
        let mut tracked = track(self.tracked);
        tracked.seen = seen;
        tracked.busy = false;
    }
}

static FOLDERS: Mutex<Vec<Folder>> = Mutex::new(Vec::new());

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
    let (mut folders, found) = find(folders(), folder);
    let index = match found {
        Some(index) => index,
        None => {
            let (lock, held) = take_lock(&folder.join(LOCK_FILE));
            let (file, id) = held.map_or((None, None), |(file, id)| (Some(Arc::new(file)), id));
            folders.push(Folder {
                path: folder.to_path_buf(),
                lock,
                file,
                id,
                lost: Arc::new(AtomicBool::new(false)),
                names: Vec::new(),
            });
            folders.len() - 1
        }
    };
    let entry = &mut folders[index];
    // Most Mac volumes ignore case: `Prefs` and `prefs` are one file.
    if entry
        .names
        .iter()
        .any(|n| n.name.eq_ignore_ascii_case(name))
    {
        return Err(entry.path.clone());
    }
    // A later store in a folder whose lock file was replaced, and whose new
    // lock another instance took, opens as that instance's second would.
    let lock = match verify(entry) {
        Err(SaveError::LockLost) => Lock::Taken,
        _ => entry.lock,
    };
    // Busy until its open records what it loaded.
    let tracked = Arc::new(Mutex::new(Track {
        seen: Seen::Unknown,
        busy: true,
    }));
    entry.names.push(Name {
        name,
        track: Arc::clone(&tracked),
    });
    Ok((
        Registration {
            folder: entry.path.clone(),
            name,
            lost: Arc::clone(&entry.lost),
            track: tracked,
        },
        lock,
        entry.path.clone(),
    ))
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
/// other threads take.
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
    // The rare relock runs under the lock, so an open meanwhile never meets
    // this process's own fresh lock as another instance's.
    let mut folders = folders();
    match folders.iter_mut().find(|f| f.path == folder) {
        // Lost meanwhile (an open found it so): never locked again.
        Some(entry) if entry.lost.load(Ordering::Acquire) => Err(SaveError::LockLost),
        Some(entry) if entry.id == held => {
            let taken = take_lock(&path);
            install(entry, taken)
        }
        // Locked again by another save meanwhile: its answer stands.
        _ => Ok(()),
    }
}

/// [`check_lock`] for an open, under the registry's lock.
fn verify(entry: &mut Folder) -> Result<(), SaveError> {
    if entry.lock != Lock::Held {
        return Ok(());
    }
    let path = entry.path.join(LOCK_FILE);
    if still_ours(&path, entry.id, entry.file.as_deref()) {
        return Ok(());
    }
    let taken = take_lock(&path);
    install(entry, taken)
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
fn install(
    entry: &mut Folder,
    taken: (Lock, Option<(File, Option<FileId>)>),
) -> Result<(), SaveError> {
    match taken {
        (Lock::Held, Some((file, id))) => {
            // Held until the folder is marked lost: a save that starts
            // meanwhile then finds it lost before it writes.
            let tracks: Vec<MutexGuard<'_, Track>> =
                entry.names.iter().map(|name| track(&name.track)).collect();
            let written = entry.names.iter().zip(&tracks).any(|(name, tracked)| {
                !tracked.busy && changed(&entry.path, name.name, tracked.seen)
            });
            if written {
                // The new lock is let go with `file`: this process writes
                // here no more.
                entry.lock = Lock::Taken;
                entry.lost.store(true, Ordering::Release);
                return Err(SaveError::LockLost);
            }
            drop(tracks);
            entry.file = Some(Arc::new(file));
            entry.id = id;
            Ok(())
        }
        (Lock::Taken, _) => {
            entry.lock = Lock::Taken;
            entry.lost.store(true, Ordering::Release);
            Err(SaveError::LockLost)
        }
        (Lock::Failed(kind), _) => Err(SaveError::Io(kind)),
        // `take_lock` gives `Held` only with its file.
        (Lock::Held, None) => Err(SaveError::Io(io::ErrorKind::Other)),
    }
}

/// Whether the store `name`'s file in `folder` is not the one its store
/// last saw: another identity, there or gone since, or one that cannot be
/// read (counted as changed: nothing tells it is not).
fn changed(folder: &Path, name: &str, seen: Seen) -> bool {
    let now = Seen::of(fs::data_id_at(&folder.join(format!("{name}.json"))));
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
