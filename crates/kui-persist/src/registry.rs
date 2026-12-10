//! The process's folders: each one's lock, taken once, and its open names.

use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::fs;

/// The lock file each folder's first store takes.
pub(crate) const LOCK_FILE: &str = ".kui-persist.lock";

/// What the first open in a folder found when it took the folder's lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lock {
    /// This process holds the lock.
    Held,
    /// Another holder has it: a second instance of the program.
    Taken,
    /// The lock could not be taken for another reason (a volume with no
    /// file locks): the folder is written unguarded.
    Failed(io::ErrorKind),
}

struct Folder {
    path: PathBuf,
    lock: Lock,
    /// Held while the process runs: closing it would drop the lock.
    _file: Option<File>,
    names: Vec<&'static str>,
}

static FOLDERS: Mutex<Vec<Folder>> = Mutex::new(Vec::new());

/// A name registered in a folder; dropping it frees the name.
pub(crate) struct Registration {
    folder: PathBuf,
    name: &'static str,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut folders = FOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(folder) = folders.iter_mut().find(|f| f.path == self.folder) {
            folder.names.retain(|&n| n != self.name);
        }
    }
}

/// Registers `name` in the canonical folder `folder`, taking the folder's
/// lock on its first registration. `None` when the name is already open
/// there.
pub(crate) fn register(folder: &Path, name: &'static str) -> Option<(Registration, Lock)> {
    let mut folders = FOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
    let index = match folders.iter().position(|f| f.path == folder) {
        Some(index) => index,
        None => {
            let (lock, file) = take_lock(&folder.join(LOCK_FILE));
            folders.push(Folder {
                path: folder.to_path_buf(),
                lock,
                _file: file,
                names: Vec::new(),
            });
            folders.len() - 1
        }
    };
    let entry = &mut folders[index];
    // Most Mac volumes ignore case: `Prefs` and `prefs` are one file.
    if entry.names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
        return None;
    }
    entry.names.push(name);
    Some((
        Registration {
            folder: folder.to_path_buf(),
            name,
        },
        entry.lock,
    ))
}

/// Opens the lock file at `path` and takes its exclusive lock without
/// waiting. The file is kept open while the lock is held.
fn take_lock(path: &Path) -> (Lock, Option<File>) {
    let file = match fs::open_lock_file(path) {
        Ok(file) => file,
        Err(e) => return (Lock::Failed(e.kind()), None),
    };
    match fs::try_lock(&file, path) {
        Ok(()) => (Lock::Held, Some(file)),
        Err(TryLockError::WouldBlock) => (Lock::Taken, None),
        Err(TryLockError::Error(e)) => (Lock::Failed(e.kind()), None),
    }
}
