//! The write protocol: a complete temporary file, then atomic renames.

use std::io;
use std::path::{Path, PathBuf};

use crate::fs;
use crate::store::Durability;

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
    /// What ends a temporary file's name: `.tmp`, or `.<pid>.tmp` for a
    /// store that writes without the folder's lock.
    temp: String,
}

/// A store's file, `<NAME>.json` in `dir`.
pub(crate) fn main_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.json"))
}

impl Paths {
    pub(crate) fn new(dir: &Path, name: &'static str) -> Self {
        let file = |suffix: &str| dir.join(format!("{name}.json{suffix}"));
        Self {
            dir: dir.to_path_buf(),
            main: main_path(dir, name),
            bak: file(".bak"),
            tmp: file(".tmp"),
            bak_tmp: file(".bak.tmp"),
            bad: file(".bad"),
            bak_bad: file(".bak.bad"),
            name,
            temp: ".tmp".to_owned(),
        }
    }

    /// `<NAME>.json.discarded` and `<NAME>.json.bak.discarded`: where
    /// [`crate::Store::discard`] puts the files away, kept until the next
    /// discard. Made when asked for: almost no open needs them.
    pub(crate) fn discarded(&self) -> (PathBuf, PathBuf) {
        let file = |suffix: &str| self.dir.join(format!("{}.json{suffix}", self.name));
        (file(".discarded"), file(".bak.discarded"))
    }

    /// Gives the temporary files this process's own names
    /// (`<NAME>.json.<pid>.tmp`, `<NAME>.json.bak.<pid>.tmp`), for a store
    /// that writes without the folder's lock: a second such writer then
    /// never removes or renames a file this one is still writing. (A run
    /// killed mid-save leaves its two names behind; nothing else removes
    /// them.)
    pub(crate) fn own_temps(&mut self) {
        self.temp = format!(".{}.tmp", std::process::id());
        let file = |suffix: &str| self.dir.join(format!("{}.json{suffix}", self.name));
        self.tmp = file(&self.temp);
        self.bak_tmp = file(&format!(".bak{}", self.temp));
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

/// How far a save that replaced the file got.
#[derive(Debug)]
pub(crate) enum Replaced {
    /// The new file and its rename are on the drive.
    Durable,
    /// The new file replaced the old one in order (a barrier save): a power
    /// loss keeps the previous or the new file, and the exit's full sync
    /// makes it durable.
    Ordered,
    /// The new file replaced the old one, but the folder's sync failed. The
    /// save is made: running the protocol again would make the new file the
    /// `.bak` and lose the previous one.
    FolderNotSynced(io::Error),
}

/// Writes `bytes` as the store's file: first what the load left pending,
/// then the protocol. On an error the previous file and `.bak` stay, what
/// is still pending stays pending, and no partial temporary file remains.
pub(crate) fn save(
    paths: &Paths,
    pending: &mut Pending,
    bytes: &[u8],
    durability: Durability,
) -> io::Result<Replaced> {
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
    replace(paths, bytes, durability)
}

/// Keeps a migrated file's original as `<NAME>.v<old>.json`: a hard link,
/// or a copy where the volume has none. The first one kept for a version
/// stays.
fn keep_aside(paths: &Paths, aside: &Aside) -> io::Result<()> {
    let target = paths.aside(aside.from);
    let kept = match fs::link(&aside.source, &target) {
        Err(e) if no_links(&e) => copy_aside(&aside.source, &target, &paths.temp),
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

/// Copies `source` to `target` whole or not at all: into a temporary file
/// first, synced, then renamed into place unless `target` exists (the
/// first kept stays). So a full disk or a kill mid-copy never leaves a
/// partial copy that a later save would take for the original.
pub(crate) fn copy_aside(source: &Path, target: &Path, ending: &str) -> io::Result<()> {
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(ending);
    let tmp = PathBuf::from(tmp);
    fs::remove(&tmp)?;
    // One writer holds the folder, so nothing can make `target` between
    // this look and the rename. (Without the lock a second writer may, and
    // its copy is of the same original.)
    if fs::exists(target)? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let copied = fs::copy_new(source, &tmp).and_then(|()| fs::rename(&tmp, target));
    if copied.is_err() {
        let _ = fs::remove(&tmp);
    }
    copied
}

/// macOS's `ENOTSUP`, which FAT and exFAT give for a hard link. The
/// toolchain's std reads it as an uncategorized error (it maps only
/// `EOPNOTSUPP`, 102, to `Unsupported`), so it is matched by number.
#[cfg(target_vendor = "apple")]
const APPLE_ENOTSUP: i32 = 45;

/// Whether `e` is a volume refusing hard links (FAT, exFAT, some network
/// homes): unsupported, or not permitted.
pub(crate) fn no_links(e: &io::Error) -> bool {
    #[cfg(target_vendor = "apple")]
    if e.raw_os_error() == Some(APPLE_ENOTSUP) {
        return true;
    }
    matches!(
        e.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
    )
}

/// The protocol:
/// 1. write `<NAME>.json.tmp` (mode 0600) and sync it: to the drive itself
///    ([`Durability::Full`]), or in order ([`Durability::Barrier`]);
/// 2. if `<NAME>.json` exists, link it as `<NAME>.json.bak.tmp` and rename
///    that over `<NAME>.json.bak`: the previous good file, not copied. A
///    volume without hard links renames `<NAME>.json` itself to the `.bak`
///    (until step 3 there is then no `<NAME>.json`, and a load reads the
///    `.bak`);
/// 3. rename the temporary file over `<NAME>.json`, an atomic replace;
/// 4. [`Durability::Full`] only: sync the folder, so the renames are on the
///    drive too.
///
/// A process killed at any step leaves the previous or the new value: the
/// temporary file is complete before the rename. A failed folder sync after
/// the rename is reported, not undone: the file is replaced.
pub(crate) fn replace(paths: &Paths, bytes: &[u8], durability: Durability) -> io::Result<Replaced> {
    // Left by a run killed mid-save: the link and the create need the names free.
    fs::remove(&paths.bak_tmp)?;
    fs::remove(&paths.tmp)?;
    let written = write_and_swap(paths, bytes, durability);
    if written.is_err() {
        let _ = fs::remove(&paths.tmp);
        let _ = fs::remove(&paths.bak_tmp);
    }
    written
}

fn write_and_swap(paths: &Paths, bytes: &[u8], durability: Durability) -> io::Result<Replaced> {
    let file = fs::write_new(&paths.tmp, bytes)?;
    match durability {
        Durability::Full => fs::sync_full(&file, &paths.tmp)?,
        Durability::Barrier => fs::sync_barrier(&file, &paths.tmp)?,
    }
    drop(file);
    match fs::link(&paths.main, &paths.bak_tmp) {
        Ok(()) => fs::rename(&paths.bak_tmp, &paths.bak)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) if no_links(&e) => fs::rename(&paths.main, &paths.bak)?,
        Err(e) => return Err(e),
    }
    fs::rename(&paths.tmp, &paths.main)?;
    if durability == Durability::Barrier {
        return Ok(Replaced::Ordered);
    }
    Ok(match fs::sync_folder(&paths.dir) {
        Ok(()) => Replaced::Durable,
        Err(e) => Replaced::FolderNotSynced(e),
    })
}
