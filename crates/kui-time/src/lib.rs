//! KUI's clock time: what a clock, a log's time column or an "as of" stamp
//! needs to show a wall-clock instant in a zone, with no allocation and no
//! zone lookup per frame.
//!
//! - [`OffsetCache`] holds a [`Zone`]'s UTC offset and the span it holds
//!   for, between two of the zone's transitions: [`OffsetCache::offset_at`]
//!   runs Jiff only when an instant leaves the span (a DST change, twice a
//!   year), and [`OffsetCache::next_change`] says when that is.
//! - [`TimeFmt`] writes a local time of day as ASCII (`HH:MM:SS.mmm`, or
//!   `h:mm:ss.mmm` on a 12-hour clock with its [`Meridiem`] beside it) into a
//!   `[u8; 16]`, every byte inside KUI's numeric alphabet, so a numeric
//!   style draws it from its figure table.
//! - [`prewarm`] loads the zone data and resolves [`Zone::Local`] off the UI
//!   thread at start. The process then keeps that zone: it changes only
//!   when [`refresh_local`] runs. On macOS, a KUI app run with the `clock`
//!   feature calls it when its locale reader finds the system zone moved
//!   (another zone, or new rules under the same name), on that reader's
//!   thread, before its windows hear of the change. The reader looks as
//!   the app starts, at midnight, when the clock is set and when a window
//!   shows again, not at the moment the zone moves.
//!
//! **Floors.** An instant is floored (Euclidean, towards the past) to the
//! second before its offset is looked up, and to the finest unit shown
//! before it is written, so what is shown never depends on how a Jiff
//! release rounds a sub-second instant: a lookup truncating towards zero
//! would read, one nanosecond before a transition before 1970, the offset
//! after it.
//!
//! **Zone data.** Named zones come from Jiff's bundled tzdb, whatever the
//! machine holds, so every machine shows the same rules. [`Zone::Local`] is
//! the system's zone (the `TZ` variable, else `/etc/localtime`), named
//! through the same data.
//!
//! The crate is std and Jiff only: no KUI crate (kui-core's dependency
//! gate).

use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use jiff::tz::{TimeZone, TimeZoneDatabase};

mod fmt;
mod offset;

pub use fmt::{Meridiem, TIME_BYTES, TimeFmt};
pub use offset::OffsetCache;

/// Nanoseconds in a second.
pub(crate) const NS_PER_S: i64 = 1_000_000_000;

/// A zone a clock shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Zone {
    /// `America/New_York`, from the bundled tzdb: a clock pinned to New York time.
    NewYork,
    /// The system's zone, as [`prewarm`] or the last [`refresh_local`]
    /// resolved it (or as [`OffsetCache::new`] resolves it, when neither
    /// has run). A `TZ` that Jiff cannot resolve gives a zone with no name
    /// that reads as UTC; [`OffsetCache::is_unknown`] tells it.
    Local,
}

impl Zone {
    /// The zone's rules: a cheap clone of a shared handle once loaded.
    fn resolve(self) -> TimeZone {
        match self {
            Self::NewYork => BUNDLED
                .get("America/New_York")
                .expect("the bundled tzdb holds America/New_York"),
            Self::Local => {
                let mut slot = lock_local();
                slot.get_or_insert_with(TimeZone::system).clone()
            }
        }
    }
}

/// Jiff's bundled tzdb: the named zones' one source.
static BUNDLED: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);

/// The system's zone as last resolved: the one state here shared between
/// threads. [`prewarm`]'s worker and a window's [`refresh_local`] write it;
/// [`OffsetCache::new`] reads it. Each takes the lock once per call, never
/// per frame.
static LOCAL: Mutex<Option<TimeZone>> = Mutex::new(None);

fn lock_local() -> MutexGuard<'static, Option<TimeZone>> {
    // A panic while holding it left an `Option` of a shared handle: whole.
    LOCAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Load the zone data and resolve [`Zone::Local`], so a clock's first
/// [`OffsetCache`] parses nothing.
///
/// Call it once at start, on a worker (kui-app does, behind its `clock`
/// feature): it reads files and the environment.
///
/// It fills the [`Zone::Local`] slot only while the slot is empty, so it
/// never overwrites a [`refresh_local`] that ran first.
pub fn prewarm() {
    let _ = Zone::NewYork.resolve();
    let local = TimeZone::system();
    let mut slot = lock_local();
    if slot.is_none() {
        *slot = Some(local);
    }
}

/// Resolve [`Zone::Local`] again: the system's zone changed.
///
/// Jiff keeps the system zone for five minutes, so this first resets Jiff's
/// cache, then reads the zone and stores it for the next
/// [`OffsetCache::new`]. A cache made before keeps its zone until it is
/// made again.
///
/// Nothing else reads the system's zone again: until this runs, every new
/// cache gets the zone resolved first. On macOS, a KUI app's run calls it
/// when its locale reader finds the system zone moved (another zone, or
/// new rules under the same name), on that reader's thread, before its
/// windows bump their zone epoch (off Paint); a process outside such a run
/// calls it itself.
///
/// It reads files and the environment; calling it twice stores the same
/// zone twice. It holds the slot's lock from the reset to the store, so of
/// two racing calls the later reader stores last.
pub fn refresh_local() {
    let mut slot = lock_local();
    jiff::tz::reset_system_time_zone_cache();
    *slot = Some(TimeZone::system());
}
