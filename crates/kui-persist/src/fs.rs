//! The file-system calls a store makes, each one std call, in one place.

use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

/// The mode of every file a store writes: the user's alone.
#[cfg(unix)]
const FILE_MODE: u32 = 0o600;

/// The mode of a folder a store makes.
#[cfg(unix)]
const FOLDER_MODE: u32 = 0o700;

/// Makes `dir` (mode 0700, parents too) when it is missing, and returns its
/// canonical path. A folder that exists keeps its mode.
pub(crate) fn make_folder(dir: &Path) -> io::Result<PathBuf> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(FOLDER_MODE);
    builder.create(dir)?;
    fs::canonicalize(dir)
}

/// The bytes of `path`, or `None` when there is no such file.
pub(crate) fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Removes `path`; a missing file is no error.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Creates `path` (it must not exist) with mode 0600 and writes `bytes`;
/// the open file is returned for its sync.
pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(FILE_MODE);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    Ok(file)
}

/// Syncs `file` to the drive itself: `F_FULLFSYNC` on Apple targets, where
/// a plain `fsync` stops at the drive's cache.
pub(crate) fn sync_full(file: &File) -> io::Result<()> {
    file.sync_all()
}

/// Syncs the folder `dir`, so a rename inside it is on the drive. (Unix
/// opens a folder as a file; Windows does not, and needs its own call.)
pub(crate) fn sync_folder(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// A second name for the file at `from`, at `to` (which must not exist).
pub(crate) fn link(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)
}

/// Renames `from` to `to`, replacing `to` atomically.
pub(crate) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Whether `path` names anything.
pub(crate) fn exists(path: &Path) -> io::Result<bool> {
    fs::exists(path)
}

/// Copies the file at `from` to the new file `to` (mode 0600), synced.
pub(crate) fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let bytes = fs::read(from)?;
    let file = write_new(to, &bytes)?;
    sync_full(&file)
}

/// Takes `file`'s exclusive lock without waiting (`flock`, held by this
/// open file description until it closes).
pub(crate) fn try_lock(file: &File) -> Result<(), TryLockError> {
    file.try_lock()
}

/// Opens (creating it, mode 0600) the lock file at `path`.
pub(crate) fn open_lock_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(FILE_MODE);
    options.open(path)
}
