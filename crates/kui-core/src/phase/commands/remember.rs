//! A window's remembered values ([`Remembered`]): the table its views claim
//! slots in, read and write by slot, and the hand-off the window copies
//! the changed entries into for its session.
//!
//! The table lives in the window's app box ([`WindowApp`](super::WindowApp)),
//! made at the restore or the first claim and kept for the window's life;
//! a window that remembers nothing has none. It holds at most [`CAP`]
//! entries. A claim searches it once (in setup); a read or a write goes by
//! the slot, with no search and no allocation. A write that changes an
//! entry marks it and the inline flag, so a step that changed nothing reads
//! one byte and no box; the window copies the marked entries into its
//! [`RememberHandOff`] at the end of the step that wrote them
//! ([`Phases::take_remembered`]).
//!
//! Each entry keeps the last run that claimed it. Entries no view claimed
//! this run (a tab never opened) are kept, so an unvisited view keeps its
//! value; at the cap, a new claim takes the place of the entry whose last
//! claim is oldest among those not claimed this run, so keys renamed across
//! app versions age out instead of filling the table.

use std::borrow::Cow;

use kui_types::{RememberKey, Remembered, Slot};

use super::{CommandBits, REMEMBER};
use crate::phase::{EventCx, Lease, Phases};

/// The most values a window remembers.
pub(crate) const CAP: usize = 256;

/// A set of [`CAP`] bits, one per entry.
type Bits = [u64; CAP / 64];

const fn bit(bits: &Bits, at: usize) -> bool {
    bits[at / 64] & (1 << (at % 64)) != 0
}

const fn set(bits: &mut Bits, at: usize) {
    bits[at / 64] |= 1 << (at % 64);
}

/// Each set bit's place, in order.
fn places(bits: Bits) -> impl Iterator<Item = usize> {
    bits.into_iter().enumerate().flat_map(|(word_at, word)| {
        let mut word = word;
        std::iter::from_fn(move || {
            (word != 0).then(|| {
                let at = word.trailing_zeros() as usize;
                word &= word - 1;
                word_at * 64 + at
            })
        })
    })
}

/// One remembered value: its key and sub-index, its value (`None` until
/// written or restored), and the last run that claimed it.
#[derive(Clone, Debug)]
struct Entry {
    key: Cow<'static, str>,
    sub: u16,
    value: Option<Remembered>,
    seen: u32,
}

/// The window's remembered values, with the entries changed since the last
/// take.
#[derive(Debug, Default)]
pub(super) struct RememberTable {
    entries: Vec<Entry>,
    /// Bit `i`: entry `i` changed (its value, its last claim, or its key)
    /// since the last take.
    dirty: Bits,
    /// Bit `i`: entry `i`'s key is not the one the hand-off holds there (a
    /// new claim, a claim that took an entry's place, or a restored entry
    /// the hand-off has not seen).
    renamed: Bits,
    /// Bit `i`: entry `i` was claimed this run.
    claimed: Bits,
    /// The keys whose entries a claim took the place of since the last
    /// take: the session forgets them.
    evicted: Vec<(Cow<'static, str>, u16)>,
    /// This run's number: the last run's, plus one; 0 in a window no
    /// session restored (it saves nothing, so its claims' runs are moot).
    run: u32,
}

impl RememberTable {
    /// The table the last run left: `entries` (key, sub-index, value, last
    /// claim), at most [`CAP`] of them, the most recently claimed kept.
    fn restore(
        &mut self,
        run: u32,
        entries: impl IntoIterator<Item = (Cow<'static, str>, u16, Remembered, u32)>,
    ) {
        self.run = run;
        self.entries.clear();
        self.entries.extend(
            entries
                .into_iter()
                .filter(|(_, _, value, _)| value.is_finite())
                .map(|(key, sub, value, seen)| Entry {
                    key,
                    sub,
                    value: Some(value),
                    seen,
                }),
        );
        if self.entries.len() > CAP {
            self.entries
                .sort_by_key(|entry| std::cmp::Reverse(entry.seen));
            self.entries.truncate(CAP);
        }
        self.dirty = Bits::default();
        self.claimed = Bits::default();
        self.renamed = Bits::default();
        self.evicted.clear();
        for at in 0..self.entries.len() {
            set(&mut self.renamed, at);
        }
    }

    /// The slot of `key`'s value `sub`, claimed for this run: its entry,
    /// or a new one (in the place of the stalest entry not claimed this
    /// run, at the cap). `None` when all [`CAP`] entries are claimed this
    /// run. Whether the claim changed an entry comes second.
    fn claim(&mut self, key: RememberKey, sub: u16) -> (Option<usize>, bool) {
        let found = self
            .entries
            .iter()
            .position(|entry| entry.sub == sub && entry.key == key.name());
        let fresh = Entry {
            key: Cow::Borrowed(key.name()),
            sub,
            value: None,
            seen: self.run,
        };
        let at = match found {
            Some(at) => at,
            None if self.entries.len() < CAP => {
                self.entries.push(fresh);
                set(&mut self.renamed, self.entries.len() - 1);
                self.entries.len() - 1
            }
            None => {
                let stalest = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|&(at, _)| !bit(&self.claimed, at))
                    .min_by_key(|&(at, entry)| (entry.seen, at));
                let Some((at, _)) = stalest else {
                    return (None, false);
                };
                let old = std::mem::replace(&mut self.entries[at], fresh);
                self.evicted.push((old.key, old.sub));
                set(&mut self.renamed, at);
                set(&mut self.dirty, at);
                set(&mut self.claimed, at);
                return (Some(at), true);
            }
        };
        set(&mut self.claimed, at);
        let entry = &mut self.entries[at];
        let changed = entry.seen != self.run || found.is_none();
        if changed {
            entry.seen = self.run;
            set(&mut self.dirty, at);
        }
        (Some(at), changed)
    }

    /// Entry `at`'s value.
    fn read(&self, at: usize) -> Option<Remembered> {
        self.entries.get(at).and_then(|entry| entry.value)
    }

    /// Entry `at`'s value to `value`; whether that changed it.
    fn write(&mut self, at: usize, value: Remembered) -> bool {
        let Some(entry) = self.entries.get_mut(at) else {
            return false;
        };
        if entry.value == Some(value) {
            return false;
        }
        entry.value = Some(value);
        set(&mut self.dirty, at);
        true
    }

    /// The changed entries copied into `into`, and the marks cleared;
    /// whether there were any.
    fn take(&mut self, into: &mut RememberHandOff) -> bool {
        let dirty = std::mem::take(&mut self.dirty);
        if dirty == Bits::default() {
            return false;
        }
        into.run = self.run;
        into.drops.append(&mut self.evicted);
        for at in places(dirty) {
            let entry = &self.entries[at];
            if into.entries.len() <= at {
                into.entries.resize_with(at + 1, || None);
            }
            let handed = &mut into.entries[at];
            if let Some(handed) = handed.as_mut()
                && !bit(&self.renamed, at)
            {
                // The hand-off holds this entry's key: the value moves alone.
                handed.value = entry.value;
                handed.seen = entry.seen;
            } else {
                // The key the hand-off held here, if any, was evicted, and
                // went with `evicted`.
                *handed = Some(entry.clone());
            }
            set(&mut into.pending, at);
        }
        for (word, done) in self.renamed.iter_mut().zip(dirty) {
            *word &= !done;
        }
        true
    }
}

/// The remembered values a window changed, for its session to save.
///
/// The window copies them out of its table at the end of each step that
/// changed them ([`Phases::take_remembered`]). It mirrors the table entry
/// by entry, so a copy moves values, not keys, and allocates nothing once
/// the mirror holds the keys.
#[derive(Debug)]
pub struct RememberHandOff {
    /// The table's entries as last copied, by slot.
    entries: Vec<Option<Entry>>,
    /// Bit `i`: entry `i` was copied since the last drain.
    pending: Bits,
    /// Keys whose entries another claim took the place of: their values
    /// are no longer remembered. Its first eviction allocates it.
    drops: Vec<(Cow<'static, str>, u16)>,
    /// The run that copied them.
    run: u32,
}

impl Default for RememberHandOff {
    fn default() -> Self {
        Self {
            entries: Vec::with_capacity(CAP),
            pending: Bits::default(),
            drops: Vec::new(),
            run: 0,
        }
    }
}

/// One change a [`RememberHandOff`] hands to the session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RememberChange<'a> {
    /// `key`'s value `sub` is no longer remembered.
    Drop {
        /// The value's key.
        key: &'a str,
        /// The value's sub-index.
        sub: u16,
    },
    /// `key`'s value `sub` is `value` (`None`: claimed, but never written),
    /// last claimed in run `seen`.
    Set {
        /// The value's key.
        key: &'a str,
        /// The value's sub-index.
        sub: u16,
        /// The value.
        value: Option<Remembered>,
        /// The last run that claimed it.
        seen: u32,
    },
}

impl RememberHandOff {
    /// The run that copied the changes.
    #[must_use]
    pub const fn run(&self) -> u32 {
        self.run
    }

    /// Whether a change waits to be drained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.drops.is_empty() && self.pending == Bits::default()
    }

    /// Each change since the last drain, dropped keys first, then the
    /// changed entries in slot order; the hand-off keeps its mirror and
    /// its buffers.
    pub fn drain(&mut self, mut each: impl FnMut(RememberChange<'_>)) {
        for (key, sub) in self.drops.drain(..) {
            each(RememberChange::Drop { key: &key, sub });
        }
        for at in places(std::mem::take(&mut self.pending)) {
            if let Some(Some(entry)) = self.entries.get(at) {
                each(RememberChange::Set {
                    key: &entry.key,
                    sub: entry.sub,
                    value: entry.value,
                    seen: entry.seen,
                });
            }
        }
    }
}

impl CommandBits {
    fn remembered_mut(&mut self) -> &mut RememberTable {
        &mut self.app.get_or_insert_default().remember
    }

    fn remember_claim(&mut self, key: RememberKey, sub: u16) -> Slot {
        let (at, changed) = self.remembered_mut().claim(key, sub);
        if changed {
            self.flags |= REMEMBER;
        }
        debug_assert!(
            at.is_some(),
            "remember_slot({key:?}, {sub}): the window's {CAP} remembered values are all claimed this run"
        );
        at.map_or(Slot::REFUSED, |at| Slot::at(at as u16))
    }

    fn remember_read(&self, slot: Slot) -> Option<Remembered> {
        self.app.as_ref()?.remember.read(slot.index())
    }

    fn remember_write(&mut self, slot: Slot, value: Remembered) {
        debug_assert!(
            value.is_finite(),
            "remember({slot:?}, {value:?}): a value that is not finite is never remembered"
        );
        if !value.is_finite() || slot == Slot::REFUSED {
            return;
        }
        debug_assert!(
            self.app
                .as_ref()
                .is_some_and(|app| slot.index() < app.remember.entries.len()),
            "remember({slot:?}): not a slot this window's remember_slot gave"
        );
        if let Some(app) = &mut self.app
            && app.remember.write(slot.index(), value)
        {
            self.flags |= REMEMBER;
        }
    }
}

/// The window's remembered values, from a handler or a setup.
impl Lease<'_> {
    /// Claim the slot of `key`'s value `sub` for this run: once, in setup,
    /// for each value the view remembers (several per key through `sub`,
    /// one per column, say). Reads and writes then go by the slot, with no
    /// search. A key the last run saved gives the slot its value
    /// ([`Self::restored`]).
    ///
    /// A window remembers at most 256 values. Values no view claims this
    /// run are kept; at the cap, a new claim takes the place of the one
    /// whose last claim is oldest.
    ///
    /// # Panics
    ///
    /// In a debug build, when all 256 values are claimed this run; a
    /// release build gives a slot that reads nothing and ignores writes.
    pub fn remember_slot(&mut self, key: RememberKey, sub: u16) -> Slot {
        self.phases.marks.commands.remember_claim(key, sub)
    }

    /// The value in `slot`: the one the last run saved, or the last one
    /// written this run; `None` before either. A value read back from the
    /// file is untrusted: clamp it to the view's own range.
    #[must_use]
    pub fn restored(&self, slot: Slot) -> Option<Remembered> {
        self.phases.marks.commands.remember_read(slot)
    }

    /// Remember `value` in `slot`: no search, no allocation. The window
    /// hands the values that changed to its session at the end of the
    /// step; a value equal to the one held marks nothing. Write a scroll
    /// or list position when it settles, not on every frame.
    ///
    /// # Panics
    ///
    /// In a debug build, when `value` holds a number that is not finite
    /// (a release build ignores the write), or when `slot` is not one this
    /// window's [`Self::remember_slot`] gave.
    pub fn remember(&mut self, slot: Slot, value: Remembered) {
        self.phases.marks.commands.remember_write(slot, value);
    }

    /// The values the last run saved, before the window's setup claims
    /// any: run `run`'s table. The runner calls it.
    #[doc(hidden)]
    pub fn restore_remembered(
        &mut self,
        run: u32,
        entries: impl IntoIterator<Item = (Cow<'static, str>, u16, Remembered, u32)>,
    ) {
        self.phases
            .marks
            .commands
            .remembered_mut()
            .restore(run, entries);
    }
}

/// The window's remembered values, from a handler.
impl EventCx<'_> {
    /// [`Lease::remember_slot`].
    ///
    /// # Panics
    ///
    /// As [`Lease::remember_slot`].
    pub fn remember_slot(&mut self, key: RememberKey, sub: u16) -> Slot {
        self.lease().remember_slot(key, sub)
    }

    /// [`Lease::restored`].
    pub fn restored(&mut self, slot: Slot) -> Option<Remembered> {
        self.lease().restored(slot)
    }

    /// [`Lease::remember`].
    ///
    /// # Panics
    ///
    /// As [`Lease::remember`].
    pub fn remember(&mut self, slot: Slot, value: Remembered) {
        self.lease().remember(slot, value);
    }
}

impl Phases {
    /// Whether a remembered value changed since the last take: one compare
    /// of an inline byte, so a window locks its hand-off only when it has
    /// something to copy ([`Self::take_remembered`]).
    #[inline]
    pub const fn remembered_changed(&self) -> bool {
        self.marks.commands.flags & REMEMBER != 0
    }

    /// The remembered values that changed since the last take, copied into
    /// `into`; whether any did. When none did, it costs one compare of an
    /// inline byte: the table's box is not read. The window calls it at
    /// the end of each step, and saves its session when it answers `true`.
    #[inline]
    pub fn take_remembered(&mut self, into: &mut RememberHandOff) -> bool {
        if self.marks.commands.flags & REMEMBER == 0 {
            return false;
        }
        self.take_remembered_now(into)
    }

    #[cold]
    #[inline(never)]
    fn take_remembered_now(&mut self, into: &mut RememberHandOff) -> bool {
        let bits = &mut self.marks.commands;
        bits.flags &= !REMEMBER;
        bits.app.as_mut().is_some_and(|app| app.remember.take(into))
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use kui_types::{RememberKey, Remembered, Slot};

    use super::{CAP, RememberChange, RememberHandOff};
    use crate::phase::{Config, Phases};

    const SPLIT: RememberKey = RememberKey::new("ledger.split");
    const COLS: RememberKey = RememberKey::new("ledger.cols");

    fn phases() -> Phases {
        Phases::new(Config::default(), || {}, ())
    }

    /// A change as the session takes it: `None` for a dropped key.
    type Change = (String, u16, Option<Option<Remembered>>, u32);

    /// What a take hands over now: each change, as the pull drains them.
    fn taken(phases: &mut Phases, hand_off: &mut RememberHandOff) -> Option<Vec<Change>> {
        if !phases.take_remembered(hand_off) {
            return None;
        }
        let mut changes = Vec::new();
        hand_off.drain(|change| {
            changes.push(match change {
                RememberChange::Drop { key, sub } => (key.to_owned(), sub, None, 0),
                RememberChange::Set {
                    key,
                    sub,
                    value,
                    seen,
                } => (key.to_owned(), sub, Some(value), seen),
            });
        });
        Some(changes)
    }

    fn restored<'a>(
        values: &'a [(&'static str, u16, Remembered, u32)],
    ) -> impl Iterator<Item = (Cow<'static, str>, u16, Remembered, u32)> + 'a {
        values
            .iter()
            .map(|&(key, sub, value, seen)| (Cow::Borrowed(key), sub, value, seen))
    }

    /// A window that remembers nothing has no box, and a step pays one
    /// compare: nothing is taken.
    #[test]
    fn a_window_that_remembers_nothing_takes_nothing() {
        let mut phases = phases();
        let mut hand_off = RememberHandOff::default();
        assert!(!phases.remembered_changed());
        assert!(!phases.take_remembered(&mut hand_off));
        assert!(phases.marks.commands.app.is_none(), "a box was made");
        assert!(hand_off.is_empty());
    }

    /// A claim finds the value the last run saved, by key and sub-index,
    /// and marks it claimed in this run; a second claim gives the same
    /// slot and marks nothing.
    #[test]
    fn a_claim_finds_its_restored_value_and_marks_its_run() {
        let mut phases = phases();
        let mut hand_off = RememberHandOff::default();
        phases.lease().restore_remembered(
            5,
            restored(&[
                ("ledger.cols", 1, Remembered::Int(88), 4),
                ("ledger.split", 0, Remembered::Num(0.28), 3),
            ]),
        );
        assert!(!phases.remembered_changed(), "the restore marked a change");
        let slot = phases.lease().remember_slot(SPLIT, 0);
        assert_eq!(phases.lease().restored(slot), Some(Remembered::Num(0.28)));
        let cols = phases.lease().remember_slot(COLS, 1);
        assert_eq!(phases.lease().restored(cols), Some(Remembered::Int(88)));
        let unseen = phases.lease().remember_slot(COLS, 2);
        assert_eq!(phases.lease().restored(unseen), None);
        assert_eq!(
            taken(&mut phases, &mut hand_off),
            Some(vec![
                (
                    "ledger.cols".to_owned(),
                    1,
                    Some(Some(Remembered::Int(88))),
                    5
                ),
                (
                    "ledger.split".to_owned(),
                    0,
                    Some(Some(Remembered::Num(0.28))),
                    5
                ),
                ("ledger.cols".to_owned(), 2, Some(None), 5),
            ])
        );
        assert_eq!(phases.lease().remember_slot(SPLIT, 0), slot);
        assert!(
            !phases.remembered_changed(),
            "a second claim marked a change"
        );
    }

    /// Test 68 (`remember_by_slot_dirty_only`): a write touches its entry
    /// alone, and the take copies only the entries written since the last;
    /// an equal value marks nothing.
    #[test]
    fn remember_by_slot_dirty_only() {
        let mut phases = phases();
        let mut hand_off = RememberHandOff::default();
        let slots: Vec<Slot> = (0..3)
            .map(|sub| phases.lease().remember_slot(COLS, sub))
            .collect();
        assert!(taken(&mut phases, &mut hand_off).is_some());
        phases.lease().remember(slots[1], Remembered::Num(120.0));
        // Run 0: nothing restored this window.
        assert_eq!(
            taken(&mut phases, &mut hand_off),
            Some(vec![(
                "ledger.cols".to_owned(),
                1,
                Some(Some(Remembered::Num(120.0))),
                0
            )])
        );
        phases.lease().remember(slots[1], Remembered::Num(120.0));
        assert!(
            !phases.remembered_changed(),
            "an equal value marked a change"
        );
        assert_eq!(taken(&mut phases, &mut hand_off), None);
    }

    /// Test 69, the table's half (`eviction_and_epoch`): at the cap, a new
    /// claim takes the place of the entry claimed longest ago among those
    /// not claimed this run, and the session drops that key.
    #[test]
    fn at_the_cap_a_claim_takes_the_stalest_unclaimed_place() {
        let names: Vec<&'static str> = (0..CAP)
            .map(|at| &*Box::leak(format!("view.{at}").into_boxed_str()))
            .collect();
        let mut phases = phases();
        let mut hand_off = RememberHandOff::default();
        // Entry `at` was last claimed in run 100 + at; view.7 in run 2,
        // view.9 in run 1, the stalest.
        let values: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(at, &name)| {
                let seen = match at {
                    7 => 2,
                    9 => 1,
                    _ => 100 + at as u32,
                };
                (name, 0, Remembered::Int(at as i64), seen)
            })
            .collect();
        phases.lease().restore_remembered(500, restored(&values));
        // This run claims view.9 (so it is kept), then a new key.
        let nine = phases.lease().remember_slot(RememberKey::new(names[9]), 0);
        assert_eq!(phases.lease().restored(nine), Some(Remembered::Int(9)));
        let _ = taken(&mut phases, &mut hand_off);
        let new = phases
            .lease()
            .remember_slot(RememberKey::new("ledger.tab"), 0);
        assert_eq!(new.index(), 7, "the claim did not take view.7's place");
        assert_eq!(phases.lease().restored(new), None);
        phases.lease().remember(new, Remembered::Int(2));
        assert_eq!(
            taken(&mut phases, &mut hand_off),
            Some(vec![
                ("view.7".to_owned(), 0, None, 0),
                (
                    "ledger.tab".to_owned(),
                    0,
                    Some(Some(Remembered::Int(2))),
                    500
                ),
            ])
        );
        assert_eq!(phases.lease().restored(nine), Some(Remembered::Int(9)));
    }

    /// A claim past [`CAP`] values all claimed this run is refused: a debug
    /// build panics.
    #[test]
    #[should_panic(expected = "are all claimed this run")]
    fn a_claim_past_the_cap_of_claimed_values_panics() {
        let mut phases = phases();
        for sub in 0..=CAP as u16 {
            let _ = phases.lease().remember_slot(COLS, sub);
        }
    }

    /// Test 54, the write's half (`nan_refused`): a value that is not
    /// finite is refused, a debug build panics.
    #[test]
    #[should_panic(expected = "is never remembered")]
    fn a_value_not_finite_is_refused() {
        let mut phases = phases();
        let slot = phases.lease().remember_slot(SPLIT, 0);
        phases.lease().remember(slot, Remembered::Num(f64::NAN));
    }

    /// A restore of more than [`CAP`] values keeps the most recently
    /// claimed, and a value that is not finite is not restored.
    #[test]
    fn a_restore_keeps_the_newest_values_and_no_value_not_finite() {
        let names: Vec<&'static str> = (0..=CAP)
            .map(|at| &*Box::leak(format!("old.{at}").into_boxed_str()))
            .collect();
        let mut values: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(at, &name)| (name, 0, Remembered::Int(0), at as u32 + 1))
            .collect();
        values.push(("bad", 0, Remembered::Num(f64::INFINITY), 9_999));
        let mut phases = phases();
        phases.lease().restore_remembered(9_999, restored(&values));
        let oldest = phases.lease().remember_slot(RememberKey::new(names[0]), 0);
        assert_eq!(phases.lease().restored(oldest), None, "the oldest was kept");
    }
}
