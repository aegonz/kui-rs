//! The load chain: `<NAME>.json`, then its `.bak`, then the default.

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

/// One file, as read.
enum Read<T> {
    Missing,
    /// A value; `from` is the version it was migrated from, if older.
    Value {
        value: T,
        from: Option<u32>,
    },
    /// It does not parse, does not fit `T`, or a migration refused it.
    Bad,
    /// A newer build's file.
    Newer(u32),
}

/// Loads the store's value through the chain. `writable` is false for a
/// second instance: then the chain renames nothing. An error is a file that
/// exists but could not be read (a permission or I/O error), never a file
/// that does not parse.
pub(crate) fn load<T: Persisted>(paths: &Paths, writable: bool) -> Result<Loaded<T>, OpenError> {
    let mut pending = Pending::default();
    let why = match read_one::<T>(&paths.main)? {
        Read::Value { value, from } => {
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
        Read::Newer(version) => Why::NewerFile { version },
        Read::Bad => {
            // Renamed, never linked or copied: a bad file left at `<NAME>.json`
            // would become the `.bak` at the next save, over the good one.
            pending.main_is_bad = !(writable && fs::rename(&paths.main, &paths.bad).is_ok());
            Why::Corrupt
        }
        Read::Missing => Why::Missing,
    };
    let main_newer = match why {
        Why::NewerFile { version } => Some(version),
        _ => None,
    };
    // Past a newer build's file the store writes nothing at all.
    let writable = writable && main_newer.is_none();
    let loaded = match read_one::<T>(&paths.bak)? {
        Read::Value { value, from } => {
            pending.aside = from.map(|from| Aside {
                source: paths.bak.clone(),
                from,
            });
            Loaded {
                value,
                opened: Opened::FromBackup(why),
                newer: main_newer,
                pending,
            }
        }
        Read::Newer(version) => {
            let why = if main_newer.is_some() {
                why
            } else {
                Why::NewerFile { version }
            };
            Loaded {
                value: T::default(),
                opened: Opened::Defaulted(why),
                newer: Some(main_newer.unwrap_or(version)),
                pending,
            }
        }
        Read::Bad => {
            if writable {
                // Kept for a person to look at; nothing reads it, so a
                // failed rename is harmless.
                let _ = fs::rename(&paths.bak, &paths.bak_bad);
            }
            let why = if why == Why::Missing {
                Why::Corrupt
            } else {
                why
            };
            Loaded {
                value: T::default(),
                opened: Opened::Defaulted(why),
                newer: main_newer,
                pending,
            }
        }
        Read::Missing => Loaded {
            value: T::default(),
            opened: Opened::Defaulted(why),
            newer: main_newer,
            pending,
        },
    };
    Ok(loaded)
}

fn read_one<T: Persisted>(path: &Path) -> Result<Read<T>, OpenError> {
    let bytes = fs::read(path).map_err(|error| OpenError::Read {
        path: path.to_path_buf(),
        error,
    })?;
    let Some(bytes) = bytes else {
        return Ok(Read::Missing);
    };
    Ok(match envelope::decode::<T>(&bytes, T::NAME, T::VERSION) {
        Ok(Decoded::Current(value)) => Read::Value { value, from: None },
        Ok(Decoded::Older { from, data }) => match migrate::<T>(from, data) {
            Some(value) => Read::Value {
                value,
                from: Some(from),
            },
            None => Read::Bad,
        },
        Ok(Decoded::Newer { version }) => Read::Newer(version),
        Err(_) => Read::Bad,
    })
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
