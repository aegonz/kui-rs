//! Opening the session at launch, with the guard against a launch that
//! dies while it restores.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use kui_persist::{Access, AsideError, OpenError, Opened, Pull, Store, StoreOptions};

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
    /// that had itself started from the defaults went to
    /// `session.json.discarded`, so the session set aside before it stays.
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
    /// This launch's marker, once [`Self::arm`] made it. `None` before,
    /// for a read-only store (another instance's, see [`Store::access`]),
    /// and for a store that saves when the marker could not be made.
    pub marker: Option<LaunchMarker>,
    /// The marker [`Self::arm`] makes: its path and what it says. `None`
    /// for a read-only store, and once made.
    arm: Option<(PathBuf, &'static [u8])>,
}

impl Session {
    /// Makes this launch's marker ([`Self::marker`]), just before the
    /// session's state is first applied (the window's placement, the
    /// views' remembered values): from here until
    /// [`LaunchMarker::finish`], a launch that dies is one that died while
    /// restoring. The open does not make it, so a launch that dies
    /// between the open and this call (in the app's own launch code) does
    /// not set the session aside. Once only; a read-only store makes none.
    pub fn arm(&mut self) {
        if let Some((path, says)) = self.arm.take() {
            self.marker = make_marker(path, says);
        }
    }
}

/// This launch's marker: it exists from before the window's placement and
/// view state are applied until [`LaunchMarker::finish`], so a launch that
/// finds it knows the last one died while restoring.
///
/// Dropping it leaves the file (a launch that panics must leave it): the
/// app layer finishes it once the first frame has presented with the
/// restored state, and on an exit before that, or the next launch starts
/// from the defaults. A clone names the same file: finishing either removes
/// it.
#[derive(Debug, Clone)]
pub struct LaunchMarker {
    path: PathBuf,
}

impl LaunchMarker {
    /// The restore is done: removes the marker. After an error it may
    /// still be there, and can be asked again.
    pub fn finish(&self) -> io::Result<()> {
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
/// folder), synchronously, and reads how the last launch ended.
///
/// If the last launch's marker is still there, that launch died while
/// restoring, and restoring the same state could kill this one too: the
/// session starts from the defaults. The session file and its backup are
/// set aside (`.bad`, kept for a person to look at), or, if that launch
/// had itself started from the defaults, moved to `.discarded`, so the
/// state set aside before it is kept; nothing is deleted, and the store is
/// opened once ([`Store::set_aside`], [`Store::discard`]). Only a store
/// that holds the folder acts on a marker: a read-only store (another
/// instance holds the folder) leaves the folder as it found it, and a
/// store that saves without the folder's lock (a volume with no file
/// locks) does not act on a marker it finds, which may be another
/// instance's.
///
/// This launch's marker is made by [`Session::arm`], not here. A marker
/// acted on is removed once its session is put away (or there was none),
/// so a launch that ends before it arms (it has restored nothing) leaves
/// no marker; one whose session could not be put away keeps it, and the
/// next launch tries again. A store that lost its folder meanwhile leaves
/// the marker, which is now another instance's, and makes none.
pub fn open(dir: &Path, options: StoreOptions) -> Result<Session, OpenError> {
    let (store, opened) = Store::<SessionFile>::open(dir, options)?;
    Ok(after_open(dir, store, opened))
}

/// As [`open`], with the store's pull ([`Store::open_with_pull`]): the
/// save thread runs `pull` on the session just before each save, to bring
/// in what the app layer hands off (a window's placement).
pub fn open_with_pull(
    dir: &Path,
    options: StoreOptions,
    pull: Pull<SessionFile>,
) -> Result<Session, OpenError> {
    let (store, opened) = Store::<SessionFile>::open_with_pull(dir, options, pull)?;
    Ok(after_open(dir, store, opened))
}

fn after_open(dir: &Path, store: Store<SessionFile>, opened: Opened) -> Session {
    let guarded = match store.access() {
        Access::ReadOnly(_) => {
            return Session {
                store,
                opened,
                last_launch: LastLaunch::Restored,
                marker: None,
                arm: None,
            };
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
    let defaulted = matches!(opened, Opened::Defaulted(_));
    // Whether the file holds no session this launch loaded: nothing was
    // loaded, or it was put away.
    let mut file_fresh = defaulted;
    let last_launch = match found {
        None => LastLaunch::Restored,
        Some(died) => {
            // Nothing was loaded: the value is the default already, and
            // what is there stays.
            let put_away = if defaulted {
                Ok(())
            } else if died == FROM_DEFAULTS {
                store.discard()
            } else {
                store.set_aside()
            };
            match put_away {
                Ok(()) => {
                    // Acted on: gone, so a launch that ends before it arms
                    // (it has restored nothing) leaves no marker.
                    let _ = fs::remove_file(&marker);
                    file_fresh = true;
                }
                Err(error) => {
                    // The file still holds the session that died: its
                    // state is not used, and the marker stays as found,
                    // so a launch that ends before it arms is tried again.
                    store.set(SessionFile::default());
                    if error == AsideError::LockLost {
                        // Another instance's folder now, and its marker.
                        return Session {
                            store,
                            opened,
                            last_launch: LastLaunch::DiedRestoring,
                            marker: None,
                            arm: None,
                        };
                    }
                }
            }
            LastLaunch::DiedRestoring
        }
    };
    // `defaults` only over a file that holds no loaded session: the next
    // launch moves a `defaults` launch's file to `.discarded`, not `.bad`.
    let says = if file_fresh { FROM_DEFAULTS } else { RESTORING };
    Session {
        store,
        opened,
        last_launch,
        marker: None,
        arm: Some((marker, says)),
    }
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
