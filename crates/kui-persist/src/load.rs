//! The load chain: `<NAME>.json`, then its `.bak`, then the default.

use std::panic::{self, AssertUnwindSafe};
use std::path::Path;

use serde_json::Value;

use crate::Persisted;
use crate::envelope::{self, Decoded};
use crate::fs;
use crate::store::{OpenError, Opened, Why};
use crate::write::{Aside, Paths, Pending};

/// What the chain found, and what the first save still owes.
pub(crate) struct Loaded<T> {
    pub(crate) value: T,
    pub(crate) opened: Opened,
    /// A newer build's file was found: the store must be read-only.
    pub(crate) newer: Option<u32>,
    pub(crate) pending: Pending,
}

/// A file the store cannot use.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unusable {
    Missing,
    /// It does not parse, does not fit `T`, or a migration refused it.
    Bad,
    /// A newer build's file, at this version.
    Newer(u32),
}

/// A usable file's value, and the version it was migrated from if older.
type Usable<T> = (T, Option<u32>);

/// Loads the store's value through the chain. `writable` is false for a
/// second instance. Both files are read and judged before anything is
/// renamed, and only a store that will write renames: a second instance,
/// or a store that found a newer build's file, changes nothing. An error is
/// a file that exists but could not be read (a permission or I/O error),
/// never a file that does not parse.
pub(crate) fn load<T: Persisted>(paths: &Paths, writable: bool) -> Result<Loaded<T>, OpenError> {
    let mut pending = Pending::default();
    let main = match read_one::<T>(&paths.main)? {
        Ok((value, from)) => {
            pending.aside = from.map(|from| Aside {
                source: paths.main.clone(),
                from,
            });
            let opened = from.map_or(Opened::Loaded, |from| Opened::Migrated { from });
            return Ok(Loaded {
                value,
                opened,
                newer: None,
                pending,
            });
        }
        Err(unusable) => unusable,
    };
    let bak = read_one::<T>(&paths.bak)?;
    let newer = match (main, bak.as_ref().err().copied()) {
        (Unusable::Newer(version), _) | (_, Some(Unusable::Newer(version))) => Some(version),
        _ => None,
    };
    let acts = writable && newer.is_none();
    let why = match main {
        Unusable::Missing => Why::Missing,
        Unusable::Bad => {
            // Renamed, never linked or copied: a bad file left at
            // `<NAME>.json` would become the `.bak` at the next save, over
            // the good one. If it stays, the save renames it first.
            pending.main_is_bad = !(acts && fs::rename(&paths.main, &paths.bad).is_ok());
            Why::Corrupt
        }
        Unusable::Newer(version) => Why::NewerFile { version },
    };
    let (value, opened) = match bak {
        Ok((value, from)) => {
            pending.aside = from.map(|from| Aside {
                source: paths.bak.clone(),
                from,
            });
            (value, Opened::FromBackup(why))
        }
        Err(Unusable::Newer(version)) => {
            let why = if matches!(why, Why::NewerFile { .. }) {
                why
            } else {
                Why::NewerFile { version }
            };
            (T::default(), Opened::Defaulted(why))
        }
        Err(Unusable::Bad) => {
            if acts {
                // Kept for a person to look at; nothing reads it, so a
                // failed rename is harmless.
                let _ = fs::rename(&paths.bak, &paths.bak_bad);
            }
            let why = if why == Why::Missing {
                Why::Corrupt
            } else {
                why
            };
            (T::default(), Opened::Defaulted(why))
        }
        Err(Unusable::Missing) => (T::default(), Opened::Defaulted(why)),
    };
    Ok(Loaded {
        value,
        opened,
        newer,
        pending,
    })
}

fn read_one<T: Persisted>(path: &Path) -> Result<Result<Usable<T>, Unusable>, OpenError> {
    let bytes = fs::read(path).map_err(|error| OpenError::Read {
        path: path.to_path_buf(),
        error,
    })?;
    let Some(bytes) = bytes else {
        return Ok(Err(Unusable::Missing));
    };
    // A migration or a `Deserialize` that panics on this file makes it a
    // bad file (moved aside), not a panic at every launch. The panic hook
    // has already reported it.
    let judged = panic::catch_unwind(AssertUnwindSafe(|| {
        match envelope::decode::<T>(&bytes, T::NAME, T::VERSION) {
            Ok(Decoded::Current(value)) => Ok((value, None)),
            Ok(Decoded::Older { from, data }) => {
                migrate::<T>(from, data).map_or(Err(Unusable::Bad), |value| Ok((value, Some(from))))
            }
            Ok(Decoded::Newer { version }) => Err(Unusable::Newer(version)),
            Err(_) => Err(Unusable::Bad),
        }
    }));
    Ok(judged.unwrap_or(Err(Unusable::Bad)))
}

/// Runs the migrations from version `from` up to `T::VERSION` on `data`,
/// then reads it as `T`. `None` when a step refuses it or the result does
/// not fit `T`. The schema check at open guarantees the steps exist.
fn migrate<T: Persisted>(from: u32, mut data: Value) -> Option<T> {
    let steps = &T::migrations()[(from - 1) as usize..(T::VERSION - 1) as usize];
    for step in steps {
        step(&mut data).ok()?;
    }
    serde_json::from_value(data).ok()
}
