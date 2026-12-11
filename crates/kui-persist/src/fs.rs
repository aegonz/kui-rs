//! The file-system calls a store makes, each one std call (or, on Apple,
//! one `fcntl`), in one place. The tests' seam sits under every one.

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

/// The calls, as the tests' seam names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    MakeFolder,
    Read,
    Remove,
    WriteNew,
    /// A sync to the drive itself (`F_FULLFSYNC` on Apple).
    SyncFull,
    /// An ordering sync (`F_BARRIERFSYNC` on Apple).
    SyncBarrier,
    /// A plain `fsync`, where a volume refuses the other two.
    SyncPlain,
    SyncFolder,
    Link,
    Rename,
    Exists,
    OpenLock,
    Lock,
    /// Reads the lock file's identity, before each save.
    LockId,
    /// Reads a store's file's identity, when a replaced lock file is
    /// locked again, and when an open's load has ended.
    DataId,
}

/// The seam: in tests it may record the call, fail it, crash at it, or
/// (`Ok(true)`) ask a sync to do nothing. In a build it is nothing.
#[inline]
#[cfg_attr(
    not(test),
    expect(
        clippy::unnecessary_wraps,
        reason = "the tests' seam returns its faults here"
    )
)]
fn enter(op: Op, path: &Path, to: Option<&Path>) -> io::Result<bool> {
    #[cfg(test)]
    return crate::shim::enter(op, path, to);
    #[cfg(not(test))]
    {
        let _ = (op, path, to);
        Ok(false)
    }
}

/// Makes `dir` (mode 0700, parents too) when it is missing, and returns its
/// canonical path. A folder that exists keeps its mode.
pub(crate) fn make_folder(dir: &Path) -> io::Result<PathBuf> {
    enter(Op::MakeFolder, dir, None)?;
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(FOLDER_MODE);
    builder.create(dir)?;
    fs::canonicalize(dir)
}

/// The bytes of `path`, or `None` when there is no such file.
pub(crate) fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    enter(Op::Read, path, None)?;
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Removes `path`; a missing file is no error.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    enter(Op::Remove, path, None)?;
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Creates `path` (it must not exist) with mode 0600 and writes `bytes`;
/// the open file is returned for its sync.
pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> io::Result<File> {
    enter(Op::WriteNew, path, None)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(FILE_MODE);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    Ok(file)
}

/// Syncs `file` (at `path`) to the drive itself: `F_FULLFSYNC` on Apple
/// targets, where a plain `fsync` stops at the drive's cache. A volume
/// that refuses it (some network and FUSE volumes) gets a plain `fsync`,
/// the most it offers.
pub(crate) fn sync_full(file: &File, path: &Path) -> io::Result<()> {
    let synced = match enter(Op::SyncFull, path, None) {
        Ok(true) => return Ok(()),
        Ok(false) => file.sync_all(),
        Err(e) => Err(e),
    };
    match synced {
        Err(e) if refused(&e) => sync_plain(file, path),
        other => other,
    }
}

/// Syncs `file` (at `path`) in order, without flushing the drive's cache:
/// `F_BARRIERFSYNC` on Apple targets, so the data reaches the drive before
/// any later write; a plain `fsync` elsewhere, or where it is refused.
pub(crate) fn sync_barrier(file: &File, path: &Path) -> io::Result<()> {
    let synced = match enter(Op::SyncBarrier, path, None) {
        Ok(true) => return Ok(()),
        Ok(false) => barrier(file),
        Err(e) => Err(e),
    };
    match synced {
        Err(e) if refused(&e) => sync_plain(file, path),
        other => other,
    }
}

#[cfg(target_vendor = "apple")]
fn barrier(file: &File) -> io::Result<()> {
    crate::sys::barrier(file)
}

#[cfg(not(target_vendor = "apple"))]
fn barrier(file: &File) -> io::Result<()> {
    file.sync_all()
}

fn sync_plain(file: &File, path: &Path) -> io::Result<()> {
    if enter(Op::SyncPlain, path, None)? {
        return Ok(());
    }
    #[cfg(target_vendor = "apple")]
    return crate::sys::plain_sync(file);
    #[cfg(not(target_vendor = "apple"))]
    file.sync_all()
}

/// Whether a sync was refused by the volume (not supported there), rather
/// than failed: `ENOTSUP`, `EOPNOTSUPP`, `ENOTTY` or `EINVAL` (how Linux
/// answers a folder it cannot sync). A write error (`EIO`, `ENOSPC`) is no
/// refusal, and is reported.
fn refused(e: &io::Error) -> bool {
    /// Apple's `ENOTSUP`, which std leaves uncategorized.
    #[cfg(target_vendor = "apple")]
    const ENOTSUP: i32 = 45;
    #[cfg(not(target_vendor = "apple"))]
    const ENOTSUP: i32 = -1;
    const ENOTTY: i32 = 25;
    const EINVAL: i32 = 22;
    e.kind() == io::ErrorKind::Unsupported
        || (cfg!(unix) && matches!(e.raw_os_error(), Some(ENOTSUP | ENOTTY | EINVAL)))
}

/// Syncs the file at `path` to the drive itself (the exit's one full sync
/// after ordering-only saves).
pub(crate) fn sync_full_at(path: &Path) -> io::Result<()> {
    sync_full(&File::open(path)?, path)
}

/// Syncs the folder `dir`, so a rename inside it is on the drive: to the
/// drive itself, or with a plain `fsync` where the volume refuses that. A
/// folder the volume cannot sync at all counts as synced: nothing more can
/// be done there, and a debt it could never settle would fail every flush.
/// (Unix opens a folder as a file; Windows does not, and syncs nothing
/// here until it has its own call.)
pub(crate) fn sync_folder(dir: &Path) -> io::Result<()> {
    let synced = match enter(Op::SyncFolder, dir, None) {
        Ok(true) => return Ok(()),
        Ok(false) if cfg!(windows) => return Ok(()),
        Ok(false) => File::open(dir)?.sync_all(),
        Err(e) => Err(e),
    };
    match synced {
        Err(e) if refused(&e) => match sync_plain(&File::open(dir)?, dir) {
            Err(e) if refused(&e) => Ok(()),
            other => other,
        },
        other => other,
    }
}

/// A second name for the file at `from`, at `to` (which must not exist).
pub(crate) fn link(from: &Path, to: &Path) -> io::Result<()> {
    enter(Op::Link, from, Some(to))?;
    fs::hard_link(from, to)
}

/// Renames `from` to `to`, replacing `to` atomically.
pub(crate) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    enter(Op::Rename, from, Some(to))?;
    fs::rename(from, to)
}

/// Whether `path` names anything.
pub(crate) fn exists(path: &Path) -> io::Result<bool> {
    enter(Op::Exists, path, None)?;
    fs::exists(path)
}

/// Copies the file at `from` to the new file `to` (mode 0600), synced.
pub(crate) fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let bytes = read(from)?.ok_or(io::ErrorKind::NotFound)?;
    let file = write_new(to, &bytes)?;
    sync_full(&file, to)
}

/// Takes `file`'s (at `path`) exclusive lock without waiting (`flock`,
/// held by this open file description until it closes).
pub(crate) fn try_lock(file: &File, path: &Path) -> Result<(), TryLockError> {
    enter(Op::Lock, path, None).map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            TryLockError::WouldBlock
        } else {
            TryLockError::Error(e)
        }
    })?;
    file.try_lock()
}

/// Opens (creating it, mode 0600) the lock file at `path`. One this user
/// may read but not write is opened to read: a file lock needs no more.
pub(crate) fn open_lock_file(path: &Path) -> io::Result<File> {
    enter(Op::OpenLock, path, None)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(FILE_MODE);
    match options.open(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => File::open(path),
        other => other,
    }
}

/// A file's identity: its device and inode.
pub(crate) type FileId = (u64, u64);

/// The identity of the open `file`; `None` where the platform gives none.
pub(crate) fn file_id(file: &File) -> io::Result<Option<FileId>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok(Some((meta.dev(), meta.ino())))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(None)
    }
}

/// A folder's identity (device and inode) now, following links (the
/// folders asked are canonical); `None` where the platform gives none or it
/// cannot be read. Not a step of a save, unlike [`file_id_at`]: it goes
/// around the test seam, so a save's recorded calls stay as they are.
pub(crate) fn folder_id(path: &Path) -> Option<FileId> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path).ok().map(|meta| (meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// A store's file's identity: its device, inode, length, and modification
/// time in nanoseconds. Every save replaces the file by a rename, so a file
/// another writer saved has another inode; the length and time tell a reused
/// inode number apart. (The weakest case is a FAT volume: 2 s times and
/// inode numbers made from the directory entry.) The device is in it, so a
/// remounted external or network volume reads as changed: a folder there
/// whose lock file was also replaced is lost though nobody wrote. The
/// change count and link count are left out: the `.bak` and migration hard
/// links change both on the store's own file.
pub(crate) type DataId = (u64, u64, u64, i128);

/// The identity of the store's file at `path` now, through the seam: what a
/// lock taken again compares; `None` where the platform gives none.
pub(crate) fn data_id_at(path: &Path) -> io::Result<Option<DataId>> {
    enter(Op::DataId, path, None)?;
    data_id(path)
}

/// [`data_id_at`] around the seam: what a store records after its load and
/// after each save, so a save's recorded calls stay as they are.
pub(crate) fn data_id(path: &Path) -> io::Result<Option<DataId>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path)?;
        let mtime = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
        Ok(Some((meta.dev(), meta.ino(), meta.size(), mtime)))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(None)
    }
}

/// The identity of the file at `path` now; `None` where the platform gives
/// none.
pub(crate) fn file_id_at(path: &Path) -> io::Result<Option<FileId>> {
    enter(Op::LockId, path, None)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path)?;
        Ok(Some((meta.dev(), meta.ino())))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(None)
    }
}
