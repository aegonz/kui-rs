//! The window's locale facts: its locale, today, and the time zone's
//! change count, three locals every window has from its birth, read in any
//! lane with an edge like any other local's ([`Rd::locale`], [`Rd::today`],
//! [`Rd::zone`]).
//!
//! They live in the window's states, boxed, outside the slab: no app state
//! holds them, so no state count, id or lookup changes, and a read costs
//! one load past the box. Their three source ids are the window's first,
//! past the cells', and are never freed; the read edges' columns are sized
//! for them as the window is made, so the first frame that reads one grows
//! none.
//!
//! **What a change costs.** [`Phases::set_facts`] sets each fact that
//! differs and, when no other mark waits, propagates at once, as a covered
//! window's ingest does, so a change that no node reads marks nothing: no
//! frame, no build, no present. When marks wait, a frame is asked for
//! anyway and its propagation takes the facts' with them, so a write made
//! for that frame still reads as marked ([`Local::marked`]). A node that
//! reads one re-runs in the lane that read it, and a
//! zone change also re-paints the wall-clock readers
//! ([`Phases::zone_changed`]). A node that shows a stored instant in local
//! time reads [`Rd::zone`], so it follows a zone change in Measure too.
//!
//! **What a change does not reach.** Text a node formats from the facts in
//! a phase follows them. Text formatted anywhere else does not: in setup,
//! in a handler, in a state, on another thread, a size kept for a row that
//! is not mounted, a column fitted to its text. The app's locale handlers
//! redo those (kui-app's `on_locale`). Shaping does not depend on the
//! region, and the font fallback keeps the locale the app started with.
//!
//! **A pin.** [`Lease::pin_locale`] shows an app-chosen locale (a "format
//! as" setting, a test) in place of the OS's. While it holds, the host's
//! newest locale is kept aside, and today and the zone still follow the
//! OS. Unpinned, the newest OS locale shows. A pin that moved the locale
//! is owed to the app's handlers ([`Phases::locale_owed`]): the window runs
//! them before the frame that shows it, wherever the pin was made (an
//! input handler, an undo command, an app event's handler).
//!
//! **Order.** Each value from the host is numbered
//! ([`LocaleFacts::seq`]): a window applies one only when it is newer than
//! the newest it applied, so a value that arrives late changes nothing.

use std::sync::Arc;

use kui_locale::{CivilDate, Locale, LocaleChange, LocaleFacts};

use super::lane::Lane;
use super::{Lease, Marks, Phases, Rd, Unrooted};
use crate::cells::Local;

/// Today until the host first reads it: 1970-01-01 ([`CivilDate::EPOCH`]),
/// a placeholder no read gives. The host's first read replaces it.
pub(crate) const TODAY_UNREAD: CivilDate = CivilDate::EPOCH;

/// A window's facts (its states' box).
pub(crate) struct Facts {
    locale: Local<Arc<Locale>>,
    today: Local<CivilDate>,
    zone: Local<u32>,
    /// The newest OS locale while a pin holds; `None` while none does.
    os: Option<Arc<Locale>>,
    /// The newest host value applied: 0 before the first.
    seq: u64,
}

impl Facts {
    /// The facts a window is born with, on the source ids `ids` (the
    /// locale's, today's, the zone's): the ASCII locale, today unread, and
    /// the zone's count at 0.
    pub(crate) fn new(ids: [u32; 3]) -> Self {
        let [locale, today, zone] = ids;
        Self {
            locale: Local::tracked(Locale::ascii(), locale),
            today: Local::tracked(TODAY_UNREAD, today),
            zone: Local::tracked(0, zone),
            os: None,
            seq: 0,
        }
    }

    /// Set each of `facts` that differs, unless it is not newer than the
    /// newest applied. While a pin holds, the locale is kept aside.
    fn apply(&mut self, marks: &mut Marks, facts: &LocaleFacts) -> LocaleChange {
        if facts.seq <= self.seq {
            return LocaleChange::NONE;
        }
        self.seq = facts.seq;
        let mut change = LocaleChange::NONE;
        match &mut self.os {
            Some(os) => *os = Arc::clone(&facts.locale),
            None => {
                if self.locale.set(marks, Arc::clone(&facts.locale)) {
                    change = change.union(LocaleChange::LOCALE);
                }
            }
        }
        if self.today.set(marks, facts.today) {
            change = change.union(LocaleChange::TODAY);
        }
        if self.zone.set(marks, facts.zone) {
            change = change.union(LocaleChange::ZONE);
        }
        change
    }

    /// Show `pinned`, or with `None` the newest OS locale; whether the
    /// locale shown changed. A change is owed to the app's handlers
    /// ([`Marks::locale_owed`]).
    fn pin(&mut self, marks: &mut Marks, pinned: Option<Arc<Locale>>) -> bool {
        let shown = match pinned {
            Some(pinned) => {
                if self.os.is_none() {
                    self.os = Some(Arc::clone(self.locale.current()));
                }
                pinned
            }
            None => match self.os.take() {
                Some(os) => os,
                None => return false,
            },
        };
        let changed = self.locale.set(marks, shown);
        if changed {
            marks.owe_locale();
        }
        changed
    }
}

/// `today`, unless the host has not read it yet.
fn known(today: CivilDate) -> Option<CivilDate> {
    (today != CivilDate::EPOCH).then_some(today)
}

impl<'f, L: Lane> Rd<'f, L> {
    /// The window's locale: the OS's, or the one an app pinned
    /// ([`Lease::pin_locale`]). A change to it re-runs this reader in `L`.
    #[must_use]
    pub fn locale(&self) -> &'f Locale {
        self.local(&self.states().facts().locale).as_ref()
    }

    /// Today in the system time zone. It changes when the host reports
    /// another day: at midnight, or as the clock or the zone moves; a change
    /// re-runs this reader in `L`. Until the host's first facts it is
    /// 1970-01-01 ([`CivilDate::EPOCH`]): [`Self::known_today`] tells.
    #[must_use]
    pub fn today(&self) -> CivilDate {
        *self.local(&self.states().facts().today)
    }

    /// [`Self::today`], or `None` until the host's first facts: for what
    /// must not work with a wrong day (a limit at today, a year left out).
    #[must_use]
    pub fn known_today(&self) -> Option<CivilDate> {
        known(self.today())
    }

    /// The time zone's change count. A node that turns stored instants
    /// into local times reads it, so it re-runs in `L` when the zone moves,
    /// in any lane (a wall clock's Paint follows the zone without it).
    #[must_use]
    pub fn zone(&self) -> u32 {
        *self.local(&self.states().facts().zone)
    }
}

impl Phases {
    /// Apply the host's `facts`: set each that differs from the window's,
    /// unless they are not newer than the newest applied
    /// ([`LocaleFacts::seq`]); a zone change also re-paints the wall-clock
    /// readers ([`Self::zone_changed`]). Then, when no other mark waits,
    /// propagate at once, as [`Self::ingest`] does, so
    /// [`Self::wants_frame`] answers for the readers reached: a change no
    /// node reads asks for no frame. When marks wait, a frame is asked for
    /// anyway, and its propagation takes the facts' with them: a write made
    /// for it still reads as marked ([`Local::marked`]). While a pin holds
    /// ([`Lease::pin_locale`]) the locale is kept aside, and the change
    /// does not name it. Returns what moved.
    pub fn set_facts(&mut self, facts: &LocaleFacts) -> LocaleChange {
        let waited = self.marks.wait();
        let change = self.apply_facts(facts);
        if !waited {
            self.propagate(None);
        }
        change
    }

    /// [`Self::set_facts`], running `then` with the window's lease and
    /// what moved (the facts', and what a pin moved since the last take,
    /// [`Self::take_locale_change`]) once the facts are set, when anything
    /// moved: the app's locale handlers. Their writes are marked with the
    /// facts', in the one propagation, so a handler's write no node reads
    /// asks for no frame either. Returns what moved.
    pub fn set_facts_then(
        &mut self,
        facts: &LocaleFacts,
        then: impl FnOnce(Lease<'_>, LocaleChange),
    ) -> LocaleChange {
        let waited = self.marks.wait();
        let change = self.apply_facts(facts).union(self.take_locale_change());
        if !change.is_empty() {
            then(self.lease(), change);
        }
        if !waited {
            self.propagate(None);
        }
        change
    }

    /// Set the facts that differ, and re-paint the wall clocks for a zone
    /// change; nothing is propagated.
    fn apply_facts(&mut self, facts: &LocaleFacts) -> LocaleChange {
        let change = self.states.facts_mut().apply(&mut self.marks, facts);
        if change.zone() {
            self.zone_changed();
        }
        change
    }

    /// Whether a pin moved the locale since the last
    /// [`Self::take_locale_change`]: one load from the marks, which the
    /// window checks after each dispatch.
    #[inline]
    #[must_use]
    pub const fn locale_owed(&self) -> bool {
        self.marks.locale_owed()
    }

    /// What a pin moved since the last take ([`Lease::pin_locale`]): the
    /// window runs the app's locale handlers for it before the frame that
    /// shows the pin.
    #[inline]
    pub const fn take_locale_change(&mut self) -> LocaleChange {
        if self.marks.take_locale_owed() {
            LocaleChange::LOCALE
        } else {
            LocaleChange::NONE
        }
    }

    /// The window's locale, read untracked outside the phases.
    #[must_use]
    pub fn locale(&self) -> &Arc<Locale> {
        self.states.facts().locale.value()
    }
}

impl Unrooted {
    /// Give the window the host's `facts` before setup runs, as the
    /// window opens: setup then formats with the OS's locale and today.
    /// No node exists yet, so nothing is propagated; the first frame
    /// writes everything. A later value applies only when newer
    /// ([`LocaleFacts::seq`]).
    pub fn set_facts(&mut self, facts: &LocaleFacts) {
        let _ = self.0.apply_facts(facts);
    }
}

impl Lease<'_> {
    /// The window's locale, as its nodes read it: the OS's, or the one
    /// pinned ([`Self::pin_locale`]).
    #[must_use]
    pub fn locale(&self) -> &Arc<Locale> {
        self.phases.locale()
    }

    /// Today in the system time zone, as the window's nodes read it:
    /// 1970-01-01 ([`CivilDate::EPOCH`]) until the host's first facts.
    #[must_use]
    pub fn today(&self) -> CivilDate {
        *self.phases.states.facts().today.value()
    }

    /// [`Self::today`], or `None` until the host's first facts
    /// ([`Rd::known_today`]).
    #[must_use]
    pub fn known_today(&self) -> Option<CivilDate> {
        known(self.today())
    }

    /// How many times the system time zone changed, as the window's nodes
    /// read it ([`LocaleFacts::zone`]): a reader of local times that holds
    /// another count shows them again.
    #[must_use]
    pub fn zone(&self) -> u32 {
        *self.phases.states.facts().zone.value()
    }

    /// Show `pinned` in place of the OS's locale (an app's "format as"
    /// setting, a test), until `pin_locale(None)` shows the newest OS
    /// locale again. While it holds, the OS's changes to the locale are
    /// kept aside, and today and the time zone still follow the OS.
    /// Returns whether the locale shown changed: when it did, its readers
    /// re-run at the next frame, and the window runs the app's locale
    /// handlers before that frame, after the code that pinned, wherever it
    /// ran (an input handler, an undo command, an app event's handler). A
    /// pin in setup runs none. A pin that moved the locale asks for a
    /// frame even when no node reads it: the frame whose dispatch runs the
    /// handlers, for a pin made outside one.
    pub fn pin_locale(&mut self, pinned: Option<Arc<Locale>>) -> bool {
        let phases = &mut *self.phases;
        phases.states.facts_mut().pin(&mut phases.marks, pinned)
    }

    /// Whether a pin holds ([`Self::pin_locale`]).
    #[must_use]
    pub fn locale_pinned(&self) -> bool {
        self.phases.states.facts().os.is_some()
    }
}

#[cfg(all(test, not(loom)))]
#[path = "locale_tests.rs"]
mod tests;
