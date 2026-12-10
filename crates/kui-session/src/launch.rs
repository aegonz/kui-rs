//! Opening the session at launch, with the guard against a launch that
//! dies while it restores.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use kui_persist::{Access, OpenError, Opened, Persisted, Store, StoreOptions};

use crate::file::SessionFile;

/// The launch marker's file, beside `session.json`.
pub const MARKER: &str = "session.restoring";

/// How the last launch's restore ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LastLaunch {
    /// It finished, or there was no marker to find.
    Restored,
    /// It died while restoring (its marker was still there): this launch
    /// starts from the defaults. A session it had loaded was set aside as
    /// `session.json.bad`, with its backup as `session.json.bak.bad`; one
    /// that had itself started from the defaults was removed, so the
    /// session set aside before it stays.
    DiedRestoring,
}

/// The session as opened at launch.
pub struct Session {
    /// The session's store.
    pub store: Store<SessionFile>,
    /// What the store's load found. After a launch that died while
    /// restoring, read [`Self::last_launch`] first: the value is then the
    /// default whatever this says (a file that could not be set aside is
    /// loaded and not used).
    pub opened: Opened,
    /// How the last launch's restore ended.
    pub last_launch: LastLaunch,
    /// The marker made for this launch, when the store saves. `None` for a
    /// read-only store (another instance's, see [`Store::access`]), or for
    /// a store that saves when the marker could not be made.
    pub marker: Option<LaunchMarker>,
}

/// This launch's marker: it exists from before the window's placement and
/// view state are applied until [`LaunchMarker::finish`], so a launch that
/// finds it knows the last one died while restoring.
///
/// Dropping it leaves the file (a launch that panics must leave it): the
/// app layer finishes it once the first frame has presented with the
/// restored state, and on an exit before that, or the next launch starts
/// from the defaults.
#[derive(Debug)]
pub struct LaunchMarker {
    path: PathBuf,
}

impl LaunchMarker {
    /// The restore is done: removes the marker.
    pub fn finish(self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// What a launch writes in its marker: whether its session started from
/// the defaults.
const RESTORING: &[u8] = b"restoring\n";
const FROM_DEFAULTS: &[u8] = b"defaults\n";

/// Opens the session store in `dir` (KUI's own subfolder of the app's data
/// folder), synchronously, and makes this launch's marker.
///
/// If the last launch's marker is still there, that launch died while
/// restoring, and restoring the same state could kill this one too: the
/// session starts from the defaults. The session file and its backup are
/// set aside (`.bad`, kept for a person to look at), or removed if that
/// launch had itself started from the defaults, so the state set aside
/// before it is kept. Only a store that holds the folder acts on a marker:
/// a read-only store (another instance holds the folder) leaves the folder
/// as it found it, and a store that saves without the folder's lock (a
/// volume with no file locks) makes its marker but does not act on one
/// it finds, which may be another instance's.
pub fn open(dir: &Path, options: StoreOptions) -> Result<Session, OpenError> {
    let (store, opened) = Store::<SessionFile>::open(dir, options)?;
    let guarded = match store.access() {
        Access::ReadOnly(_) => {
            return Ok(Session {
                store,
                opened,
                last_launch: LastLaunch::Restored,
                marker: None,
            });
        }
        Access::Unlocked(_) => false,
        Access::Writer => true,
    };
    let marker = dir.join(MARKER);
    let found = if guarded {
        fs::read(&marker).ok()
    } else {
        None
    };
    let (store, opened, last_launch) = match found {
        None => (store, opened, LastLaunch::Restored),
        // Nothing was loaded: the value is the default already.
        Some(_) if matches!(opened, Opened::Defaulted(_)) => {
            (store, opened, LastLaunch::DiedRestoring)
        }
        Some(died) => {
            // The store is clean, so its name is free once it drops; this
            // process keeps the folder's lock meanwhile.
            drop(store);
            let file = |suffix: &str| dir.join(format!("{}.json{suffix}", SessionFile::NAME));
            if died == FROM_DEFAULTS {
                let _ = fs::remove_file(file(""));
                let _ = fs::remove_file(file(".bak"));
            } else {
                set_aside(&file(""), &file(".bad"));
                set_aside(&file(".bak"), &file(".bak.bad"));
            }
            let (store, opened) = Store::<SessionFile>::open(dir, options)?;
            if !matches!(opened, Opened::Defaulted(_)) {
                // A file that could not be set aside: its state is not used.
                store.set(SessionFile::default());
            }
            (store, opened, LastLaunch::DiedRestoring)
        }
    };
    let from_defaults =
        last_launch == LastLaunch::DiedRestoring || matches!(opened, Opened::Defaulted(_));
    let says = if from_defaults {
        FROM_DEFAULTS
    } else {
        RESTORING
    };
    Ok(Session {
        store,
        opened,
        last_launch,
        marker: make_marker(marker, says),
    })
}

/// Renames `file` to `aside`, over an older one.
fn set_aside(file: &Path, aside: &Path) {
    // Nothing to set aside, or a rename refused: the caller then drops the
    // state the reopened store loads.
    let _ = fs::rename(file, aside);
}

fn make_marker(path: PathBuf, says: &[u8]) -> Option<LaunchMarker> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path).ok()?;
    // The last launch's marker is opened again: its mode is set here too.
    #[cfg(unix)]
    let _ = file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600));
    // A marker left empty reads as a launch that loaded its session: the
    // next launch then sets the session aside, the careful answer.
    let _ = file.write_all(says);
    Some(LaunchMarker { path })
}
