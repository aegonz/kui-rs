//! The facts a window formats with, as one value the host sends it.

use std::sync::Arc;

use crate::{CivilDate, Locale};

/// The user's facts as the host last read them: the locale, today's date
/// in the system time zone, and the zone's change count.
///
/// Each value is whole, not a difference: a window sets each fact that
/// differs from its own and leaves the rest. `seq` orders them. The host
/// numbers its reads from 1 up, and a window applies only a value newer
/// than the newest it applied, so facts that arrive late (by another path,
/// or behind a newer read) change nothing.
///
/// It lives here, below the core and the host, because both name it: the
/// host's event carries it, and the core's window applies it.
#[derive(Clone, Debug, PartialEq)]
pub struct LocaleFacts {
    /// The OS's locale, derived and checked. A window compares locales by
    /// identity (their epoch), so a read whose locale did not change must
    /// carry the same `Arc` as the one before it, or every reader of the
    /// locale re-runs.
    pub locale: Arc<Locale>,
    /// Today in the system time zone.
    pub today: CivilDate,
    /// How many times the system time zone has changed: a window that
    /// holds another count re-reads its local times.
    pub zone: u32,
    /// The read's number, from 1: a window ignores a value at or below the
    /// newest it applied.
    pub seq: u64,
}

impl LocaleFacts {
    /// The facts `locale`, `today` and `zone`, as the host's read `seq`.
    #[must_use]
    pub const fn new(locale: Arc<Locale>, today: CivilDate, zone: u32, seq: u64) -> Self {
        Self {
            locale,
            today,
            zone,
            seq,
        }
    }
}

/// Which of a window's facts a change moved: its locale, today, the time
/// zone. A window's locale handlers get it, so each redoes only what the
/// facts it moved feed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LocaleChange(u8);

impl LocaleChange {
    /// Nothing moved.
    pub const NONE: Self = Self(0);
    /// The locale moved.
    pub const LOCALE: Self = Self(1);
    /// Today moved.
    pub const TODAY: Self = Self(1 << 1);
    /// The time zone moved.
    pub const ZONE: Self = Self(1 << 2);

    /// Whether the locale moved.
    #[must_use]
    pub const fn locale(self) -> bool {
        self.0 & Self::LOCALE.0 != 0
    }

    /// Whether today moved.
    #[must_use]
    pub const fn today(self) -> bool {
        self.0 & Self::TODAY.0 != 0
    }

    /// Whether the time zone moved.
    #[must_use]
    pub const fn zone(self) -> bool {
        self.0 & Self::ZONE.0 != 0
    }

    /// Whether nothing moved.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// What either moved.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host's event carries it: it stays small (four words: the
    /// locale, the date with the zone's count, and the read's number).
    #[test]
    fn it_is_four_words() {
        assert_eq!(size_of::<LocaleFacts>(), 32);
    }

    #[test]
    fn a_change_names_what_moved() {
        let both = LocaleChange::LOCALE.union(LocaleChange::ZONE);
        assert!(both.locale() && both.zone() && !both.today() && !both.is_empty());
        assert!(LocaleChange::TODAY.today() && !LocaleChange::TODAY.locale());
        assert!(LocaleChange::NONE.is_empty());
        assert_eq!(LocaleChange::default(), LocaleChange::NONE);
    }

    #[test]
    fn new_keeps_each_fact() {
        let day = CivilDate::new(2026, 12, 16).expect("a day");
        let facts = LocaleFacts::new(Locale::ascii(), day, 3, 7);
        assert!(Arc::ptr_eq(&facts.locale, &Locale::ascii()));
        assert_eq!((facts.today, facts.zone, facts.seq), (day, 3, 7));
    }
}
