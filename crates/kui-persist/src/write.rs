//! The write protocol: a complete temporary file, then atomic renames.

use std::io;
use std::path::{Path, PathBuf};

use crate::fs;

/// A store's files, all in its folder.
pub(crate) struct Paths {
    pub(crate) dir: PathBuf,
    /// `<NAME>.json`: the value.
    pub(crate) main: PathBuf,
    /// `<NAME>.json.bak`: the previous good file.
    pub(crate) bak: PathBuf,
    /// `<NAME>.json.tmp`: the next file, while it is written.
    pub(crate) tmp: PathBuf,
    /// `<NAME>.json.bak.tmp`: the next `.bak`, between its link and rename.
    pub(crate) bak_tmp: PathBuf,
    /// `<NAME>.json.bad`: a file that did not load.
    pub(crate) bad: PathBuf,
    /// `<NAME>.json.bak.bad`: a `.bak` that did not load.
    pub(crate) bak_bad: PathBuf,
    name: &'static str,
}

impl Paths {
    pub(crate) fn new(dir: &Path, name: &'static str) -> Self {
        let file = |suffix: &str| dir.join(format!("{name}.json{suffix}"));
        Self {
            dir: dir.to_path_buf(),
            main: file(""),
            bak: file(".bak"),
            tmp: file(".tmp"),
            bak_tmp: file(".bak.tmp"),
            bad: file(".bad"),
            bak_bad: file(".bak.bad"),
            name,
        }
    }

    /// `<NAME>.v<version>.json`: a migrated file's original.
    pub(crate) fn aside(&self, version: u32) -> PathBuf {
        self.dir.join(format!("{}.v{version}.json", self.name))
    }
}

/// A migrated file whose original the first save keeps aside.
pub(crate) struct Aside {
    /// The file the value was migrated from: `<NAME>.json` or its `.bak`.
    pub(crate) source: PathBuf,
    pub(crate) from: u32,
}

/// What the load left for the first save to do before it writes.
#[derive(Default)]
pub(crate) struct Pending {
    /// `<NAME>.json` holds a bad file the load could not rename to `.bad`:
    /// the save renames it first, so it never becomes the `.bak`.
    pub(crate) main_is_bad: bool,
    pub(crate) aside: Option<Aside>,
}

/// Writes `bytes` as the store's file: first what the load left pending,
/// then the protocol. On an error the previous file and `.bak` stay, what
/// is still pending stays pending, and no partial temporary file remains.
pub(crate) fn save(paths: &Paths, pending: &mut Pending, bytes: &[u8]) -> io::Result<()> {
    if pending.main_is_bad {
        match fs::rename(&paths.main, &paths.bad) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => pending.main_is_bad = false,
        }
    }
    if let Some(aside) = &pending.aside {
        keep_aside(paths, aside)?;
        pending.aside = None;
    }
    replace(paths, bytes)
}

/// Keeps a migrated file's original as `<NAME>.v<old>.json`: a hard link,
/// or a copy where the volume has none. The first one kept for a version
/// stays.
fn keep_aside(paths: &Paths, aside: &Aside) -> io::Result<()> {
    let target = paths.aside(aside.from);
    let kept = match fs::link(&aside.source, &target) {
        Err(e) if no_links(&e) => fs::copy_new(&aside.source, &target),
        other => other,
    };
    match kept {
        // One per old version, the first kept; a source that is gone has
        // nothing left to keep.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Whether `e` is a volume refusing hard links (exFAT, some network homes).
fn no_links(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
    )
}

/// The protocol, for a store whose every save reaches the drive:
/// 1. write `<NAME>.json.tmp` (mode 0600) and sync it to the drive;
/// 2. if `<NAME>.json` exists, link it as `<NAME>.json.bak.tmp` and rename
///    that over `<NAME>.json.bak`: the previous good file, not copied;
/// 3. rename the temporary file over `<NAME>.json`, an atomic replace;
/// 4. sync the folder, so the renames are on the drive too.
///
/// A process killed at any step leaves `<NAME>.json` holding the previous
/// or the new value: the temporary file is complete before the rename.
pub(crate) fn replace(paths: &Paths, bytes: &[u8]) -> io::Result<()> {
    // Left by a run killed mid-save: the link and the create need the names free.
    fs::remove(&paths.bak_tmp)?;
    fs::remove(&paths.tmp)?;
    let written = write_and_swap(paths, bytes);
    if written.is_err() {
        let _ = fs::remove(&paths.tmp);
        let _ = fs::remove(&paths.bak_tmp);
    }
    written
}

fn write_and_swap(paths: &Paths, bytes: &[u8]) -> io::Result<()> {
    let file = fs::write_new(&paths.tmp, bytes)?;
    fs::sync_full(&file)?;
    drop(file);
    match fs::link(&paths.main, &paths.bak_tmp) {
        Ok(()) => fs::rename(&paths.bak_tmp, &paths.bak)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::rename(&paths.tmp, &paths.main)?;
    fs::sync_folder(&paths.dir)
}
