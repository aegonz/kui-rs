//! Opening the session at launch, with the guard against a launch that
//! dies while it restores.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use kui_persist::{Access, OpenError, Opened, Persisted, Store, StoreOptions};

use crate::file::SessionFile;

/// The launch marker's file, beside `session.json`.
pub const MARKER: &str = "session.restoring";

/// How the last launch's restore ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastLaunch {
    /// It finished, or there was no marker to find.
    Restored,
    /// It died while restoring (its marker was still there): its session
    /// was set aside as `session.json.bad`, with its backup as
    /// `session.json.bak.bad`, and this launch starts from the defaults.
    DiedRestoring,
}

/// The session as opened at launch.
pub struct Session {
    pub store: Store<SessionFile>,
    /// What the store's load found.
    pub opened: Opened,
    pub last_launch: LastLaunch,
    /// The marker made for this launch, when the store saves (none for a
    /// read-only store, such as a second instance's, or when it could not
    /// be made).
    pub marker: Option<LaunchMarker>,
}

/// This launch's marker: it exists from before the window's placement and
/// view state are applied until [`LaunchMarker::finish`], so a launch that
/// finds it knows the last one died while restoring.
#[must_use = "a marker never finished makes the next launch start from the defaults"]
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

/// Opens the session store in `dir` (KUI's own subfolder of the app's data
/// folder), synchronously, and makes this launch's marker.
///
/// If the last launch's marker is still there, that launch died while
/// restoring, and restoring the same state could kill this one too: the
/// session file and its backup are set aside (`.bad`, kept for a person to
/// look at) and the session starts from the defaults. Only a store that
/// saves acts on the marker or makes one: a read-only store (another
/// instance holds the folder) leaves the folder as it found it.
pub fn open(dir: &Path, options: StoreOptions) -> Result<Session, OpenError> {
    let (store, opened) = Store::<SessionFile>::open(dir, options)?;
    if matches!(store.access(), Access::ReadOnly(_)) {
        return Ok(Session {
            store,
            opened,
            last_launch: LastLaunch::Restored,
            marker: None,
        });
    }
    let marker = dir.join(MARKER);
    let (store, opened, last_launch) = if marker.exists() {
        // The store is clean, so its name is free once it drops; this
        // process keeps the folder's lock meanwhile.
        drop(store);
        let file = |suffix: &str| dir.join(format!("{}.json{suffix}", SessionFile::NAME));
        set_aside(&file(""), &file(".bad"));
        set_aside(&file(".bak"), &file(".bak.bad"));
        let (store, opened) = Store::<SessionFile>::open(dir, options)?;
        if !matches!(opened, Opened::Defaulted(_)) {
            // A file that could not be set aside: its state is not used.
            store.set(SessionFile::default());
        }
        (store, opened, LastLaunch::DiedRestoring)
    } else {
        (store, opened, LastLaunch::Restored)
    };
    Ok(Session {
        store,
        opened,
        last_launch,
        marker: make_marker(marker),
    })
}

/// Renames `file` to `aside`, over an older one.
fn set_aside(file: &Path, aside: &Path) {
    // Nothing to set aside, or a rename refused: the caller then drops the
    // state the reopened store loads.
    let _ = fs::rename(file, aside);
}

fn make_marker(path: PathBuf) -> Option<LaunchMarker> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path).ok().map(|_| LaunchMarker { path })
}
