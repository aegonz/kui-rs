//! A window's remembered values ([`Remembered`]): the table its views claim
//! slots in, read and write by slot, and the hand-off the window copies
//! the changed entries into for its session.
//!
//! The table lives in the window's app box ([`WindowApp`](super::WindowApp)),
//! made at a restore of saved values or at the first claim, and kept for
//! the window's life; a window that remembers nothing has none. It holds
//! at most [`CAP`] entries. A claim searches it once per mount (in setup,
//! or each time a node's init runs; a key's static string is found by its
//! address before its text is compared); a read or a write goes by the
//! slot, with no search and no allocation. A write that changes an entry
//! marks it and the inline flag, so a step that changed nothing reads one
//! byte and no box; the window copies the marked entries into its
//! [`RememberHandOff`] at the end of the step that wrote them
//! ([`Phases::take_remembered`]).
//!
//! Each restored entry keeps the last run that claimed it; the session
//! stamps this run on each entry it is handed (every one was claimed this
//! run). Until the run's first change (a write, or a key no longer
//! remembered) a claim hands nothing over: the entries claimed so far go
//! with that change, so a launch that changes nothing leaves the saved file
//! as it was, and its run does not count. Once the run has handed a change
//! over, a first claim is a change of its own (a view mounted late), so
//! every entry claimed in a run that counts is stamped with it. Entries no
//! view claimed this run (a tab never opened) are kept, so an unvisited
//! view keeps its value; at the cap, a new claim takes the place of the
//! entry whose last claim is oldest among those not claimed this run, so
//! keys renamed across app versions age out instead of filling the table.

use std::borrow::Cow;

use kui_types::{RememberKey, Remembered, Slot};

use super::{CommandBits, REMEMBER};
use crate::phase::{EventCx, InitCx, Lease, Phases};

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
/// written or restored), and, restored, the last run that claimed it.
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
    /// Bit `i`: entry `i` changed (its value, or the key in its place)
    /// since the last take. Only an entry claimed this run is marked, so an
    /// entry the hand-off mirrors keeps its place and its key for the run:
    /// no claim takes its place.
    dirty: Bits,
    /// Bit `i`: entry `i` was claimed this run.
    claimed: Bits,
    /// Bit `i`: entry `i` was claimed this run, before its first change,
    /// and not yet handed over: it goes with that change, so the session
    /// stamps this run on it.
    unstamped: Bits,
    /// Whether a take this run handed a change over: from then on a first
    /// claim is a change.
    counted: bool,
    /// The keys no longer remembered since the last take (a claim took
    /// their entry's place, or the restore left them out): the session
    /// forgets them.
    evicted: Vec<(Cow<'static, str>, u16)>,
}

impl RememberTable {
    /// The table the last run left: `entries` (key, sub-index, value, last
    /// claim), at most [`CAP`] of them, the most recently claimed kept.
    /// Those left out (past the cap, or a value that is not finite) are
    /// evicted, for the session to forget; whether there are any.
    fn restore(
        &mut self,
        entries: impl IntoIterator<Item = (Cow<'static, str>, u16, Remembered, u32)>,
    ) -> bool {
        // A restore after a claim is refused (a debug build stops at
        // `restore_remembered`), so a slot given out keeps naming its value.
        if self.claimed != Bits::default() {
            return false;
        }
        self.entries.clear();
        self.evicted.clear();
        for (key, sub, value, seen) in entries {
            if value.is_finite() {
                self.entries.push(Entry {
                    key,
                    sub,
                    value: Some(value),
                    seen,
                });
            } else {
                self.evicted.push((key, sub));
            }
        }
        if self.entries.len() > CAP {
            self.entries
                .sort_by_key(|entry| std::cmp::Reverse(entry.seen));
            self.evicted.extend(
                self.entries
                    .drain(CAP..)
                    .map(|entry| (entry.key, entry.sub)),
            );
        }
        self.dirty = Bits::default();
        !self.evicted.is_empty()
    }

    /// The slot of `key`'s value `sub`, claimed for this run: its entry,
    /// or a new one (in the place of the stalest entry not claimed this
    /// run, at the cap). `None` when all [`CAP`] entries are claimed this
    /// run. Whether the claim made a change to hand over (a key it evicted,
    /// or a first claim once the run has handed a change over) comes
    /// second.
    fn claim(&mut self, key: RememberKey, sub: u16) -> (Option<usize>, bool) {
        let name = key.name();
        // A view's key is a static string: an entry it claimed before holds
        // that very string, found by its address with no text compare.
        let found = self.entries.iter().position(|entry| {
            entry.sub == sub
                && (std::ptr::eq(entry.key.as_ptr(), name.as_ptr())
                    && entry.key.len() == name.len()
                    || entry.key == name)
        });
        let fresh = Entry {
            key: Cow::Borrowed(key.name()),
            sub,
            value: None,
            seen: 0,
        };
        let at = match found {
            Some(at) => {
                // A restored key (read from the file) gives way to the
                // view's static one: its string is freed, and the take's
                // copy of the entry allocates nothing.
                if let Cow::Owned(_) = self.entries[at].key {
                    self.entries[at].key = Cow::Borrowed(key.name());
                }
                at
            }
            None if self.entries.len() < CAP => {
                self.entries.push(fresh);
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
                set(&mut self.dirty, at);
                set(&mut self.claimed, at);
                return (Some(at), true);
            }
        };
        // The first claim this run marks the entry for the session to stamp
        // this run on it (its value is not stale): with the run's first
        // change, or now, once the run has handed one over.
        if bit(&self.claimed, at) {
            return (Some(at), false);
        }
        set(&mut self.claimed, at);
        if self.counted {
            set(&mut self.dirty, at);
        } else {
            set(&mut self.unstamped, at);
        }
        (Some(at), self.counted)
    }

    /// Entry `at`'s value.
    fn read(&self, at: usize) -> Option<Remembered> {
        self.entries.get(at).and_then(|entry| entry.value)
    }

    /// Whether entry `at` was claimed this run.
    fn claimed(&self, at: usize) -> bool {
        at < CAP && bit(&self.claimed, at)
    }

    /// Entry `at`'s value to `value`; whether that changed it. An entry not
    /// claimed this run is left alone: its slot came from another table or
    /// was made by hand, and would save the value under another key.
    fn write(&mut self, at: usize, value: Remembered) -> bool {
        if !self.claimed(at) {
            return false;
        }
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

    /// The changed entries and the evicted keys moved into `into`, with
    /// every entry claimed this run and not yet handed over, and the marks
    /// cleared; whether there was a change. A claim before the run's first
    /// change is none.
    fn take(&mut self, into: &mut RememberHandOff) -> bool {
        let mut dirty = std::mem::take(&mut self.dirty);
        if dirty == Bits::default() && self.evicted.is_empty() {
            return false;
        }
        for (word, claimed) in dirty.iter_mut().zip(std::mem::take(&mut self.unstamped)) {
            *word |= claimed;
        }
        self.counted = true;
        // When the session has taken the last drops (the usual case), the
        // hand-off's buffer is empty and the two swap: nothing allocates
        // here, under the hand-off's lock, and the next eviction allocates
        // at its claim if the buffer it gets has no room. When it has not
        // (two evicting steps within one save's quiet period), the new
        // drops are appended, which can allocate.
        if into.drops.is_empty() {
            std::mem::swap(&mut into.drops, &mut self.evicted);
        } else {
            into.drops.append(&mut self.evicted);
        }
        for at in places(dirty) {
            let entry = &self.entries[at];
            if into.entries.len() <= at {
                into.entries.resize_with(at + 1, || None);
            }
            match &mut into.entries[at] {
                Some(handed) => {
                    // A marked entry was claimed this run, so no claim took
                    // its place: the hand-off holds its key, and the value
                    // moves alone.
                    debug_assert!(
                        handed.sub == entry.sub && handed.key == entry.key,
                        "remembered entry {at}: its key changed while the hand-off mirrored it"
                    );
                    handed.value = entry.value;
                }
                handed @ None => *handed = Some(entry.clone()),
            }
            set(&mut into.pending, at);
        }
        true
    }
}

/// The remembered values a window changed, for its session to save.
///
/// The window copies them out of its table at the end of each step that
/// changed them ([`Phases::take_remembered`]). It mirrors the table entry
/// by entry, so a copy moves values, not keys, and allocates nothing once
/// the mirror holds the keys. The mirror's room for all 256 entries (about
/// 12 KiB) is made with the hand-off, for every saving session, a window
/// that remembers nothing included, and the keys no longer remembered swap
/// buffers with the table's (unless the session has not taken the last
/// ones yet): so no copy allocates under the lock on the UI thread. The
/// session takes the changes out under the same lock, into a
/// [`RememberBatch`], and saves them after letting it go.
#[doc(hidden)]
#[derive(Debug)]
pub struct RememberHandOff {
    /// The table's entries as last copied, by slot.
    entries: Vec<Option<Entry>>,
    /// Bit `i`: entry `i` was copied since the last drain.
    pending: Bits,
    /// Keys no longer remembered (another claim took their entry's place,
    /// or the restore left them out). Its first eviction allocates it.
    drops: Vec<(Cow<'static, str>, u16)>,
}

impl Default for RememberHandOff {
    fn default() -> Self {
        Self {
            entries: Vec::with_capacity(CAP),
            pending: Bits::default(),
            drops: Vec::new(),
        }
    }
}

/// One change a [`RememberHandOff`] hands to the session.
#[doc(hidden)]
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
    /// and it was claimed this run.
    Set {
        /// The value's key.
        key: &'a str,
        /// The value's sub-index.
        sub: u16,
        /// The value.
        value: Option<Remembered>,
    },
}

impl RememberHandOff {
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
                });
            }
        }
    }

    /// Moves every change since the last drain into `batch`, for the
    /// session to apply once it has let the hand-off's lock go: the UI
    /// thread takes that lock at the end of a step that changed a value,
    /// so the session holds it only for this copy. It allocates nothing:
    /// the dropped keys swap buffers with the batch's, the batch has room
    /// for every entry, and a changed entry's key is the view's static one
    /// (only an entry claimed this run is handed over, and a claim gives it
    /// the view's key), so its copy is a pointer and a length.
    pub fn drain_into(&mut self, batch: &mut RememberBatch) {
        debug_assert!(batch.is_empty(), "a batch not yet applied");
        std::mem::swap(&mut self.drops, &mut batch.drops);
        for at in places(std::mem::take(&mut self.pending)) {
            if let Some(Some(entry)) = self.entries.get(at) {
                debug_assert!(
                    matches!(entry.key, Cow::Borrowed(_)),
                    "a changed entry keeps a restored key"
                );
                batch.sets.push((entry.key.clone(), entry.sub, entry.value));
            }
        }
    }
}

/// The changes a session copied out of a [`RememberHandOff`]
/// ([`RememberHandOff::drain_into`]), to apply after it lets the hand-off's
/// lock go. Made once per session, with room for every entry, and reused:
/// applying it keeps its buffers.
#[doc(hidden)]
#[derive(Debug)]
pub struct RememberBatch {
    /// Keys no longer remembered, swapped in from the hand-off.
    drops: Vec<(Cow<'static, str>, u16)>,
    /// The changed entries, in slot order.
    sets: Vec<(Cow<'static, str>, u16, Option<Remembered>)>,
}

impl Default for RememberBatch {
    fn default() -> Self {
        Self {
            drops: Vec::new(),
            sets: Vec::with_capacity(CAP),
        }
    }
}

impl RememberBatch {
    /// Whether it holds no change.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.drops.is_empty() && self.sets.is_empty()
    }

    /// Each change it holds, dropped keys first, then the changed entries
    /// in slot order, as [`RememberHandOff::drain`] gives them; it is
    /// empty after, with its buffers kept.
    pub fn apply(&mut self, mut each: impl FnMut(RememberChange<'_>)) {
        for (key, sub) in self.drops.drain(..) {
            each(RememberChange::Drop { key: &key, sub });
        }
        for (key, sub, value) in self.sets.drain(..) {
            each(RememberChange::Set {
                key: &key,
                sub,
                value,
            });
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
                .is_some_and(|app| app.remember.claimed(slot.index())),
            "remember({slot:?}): not a slot this window's remember_slot gave this run"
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
    /// Claim the slot of `key`'s value `sub` for this run: once, in setup
    /// or in the node's init ([`InitCx::remember_slot`]), for each value
    /// the view remembers (several per key through `sub`,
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

    /// The values the last run saved (key, sub-index, value, the last run
    /// that claimed it), before the window's setup claims any: the runner
    /// calls it. None makes no table; those past the cap (the stalest) and
    /// any value that is not finite are left out, and the session forgets
    /// them.
    ///
    /// # Panics
    ///
    /// In a debug build, after a claim: the slots it gave would name other
    /// values.
    #[doc(hidden)]
    pub fn restore_remembered(
        &mut self,
        entries: impl IntoIterator<Item = (Cow<'static, str>, u16, Remembered, u32)>,
    ) {
        let mut entries = entries.into_iter().peekable();
        if entries.peek().is_none() {
            return;
        }
        let bits = &mut self.phases.marks.commands;
        debug_assert!(
            (bits.app.as_ref()).is_none_or(|app| app.remember.claimed == Bits::default()),
            "restore_remembered after a claim: the slots it gave would name other values"
        );
        if bits.remembered_mut().restore(entries) {
            bits.flags |= REMEMBER;
        }
    }
}

/// The window's remembered values, from a node's init: it claims its
/// values there and reads them before its first Build, so its first frame
/// is built from them.
impl InitCx<'_> {
    /// [`Lease::remember_slot`].
    ///
    /// # Panics
    ///
    /// As [`Lease::remember_slot`].
    pub fn remember_slot(&mut self, key: RememberKey, sub: u16) -> Slot {
        self.remembered.remember_claim(key, sub)
    }

    /// [`Lease::restored`].
    #[must_use]
    pub fn restored(&self, slot: Slot) -> Option<Remembered> {
        self.remembered.remember_read(slot)
    }

    /// [`Lease::remember`].
    ///
    /// # Panics
    ///
    /// As [`Lease::remember`].
    pub fn remember(&mut self, slot: Slot, value: Remembered) {
        self.remembered.remember_write(slot, value);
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

    /// [`Lease::restored`] (through the handler's lease, so `&mut`).
    #[must_use]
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
    #[doc(hidden)]
    #[inline]
    pub const fn remembered_changed(&self) -> bool {
        self.marks.commands.flags & REMEMBER != 0
    }

    /// The remembered values that changed since the last take, copied into
    /// `into`; whether any did. When none did, it costs one compare of an
    /// inline byte: the table's box is not read. The window calls it at
    /// the end of each step, and saves its session when it answers `true`.
    #[doc(hidden)]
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

    use kui_records::{DeltaCapacity, FrameDelta};

    use super::{Bits, CAP, RememberChange, RememberHandOff, RememberTable};
    use crate::node::{MountSpec, NodeKind};
    use crate::phase::{Body, Config, InitCx, Phases};
    use crate::slots::At;

    const SPLIT: RememberKey = RememberKey::new("ledger.split");
    const COLS: RememberKey = RememberKey::new("ledger.cols");

    fn phases() -> Phases {
        Phases::new(Config::default(), || {}, ())
    }

    /// A change as the session takes it: `None` for a dropped key.
    type Change = (String, u16, Option<Option<Remembered>>);

    /// What a take hands over now: each change, as the pull drains them.
    fn taken(phases: &mut Phases, hand_off: &mut RememberHandOff) -> Option<Vec<Change>> {
        if !phases.take_remembered(hand_off) {
            return None;
        }
        let mut changes = Vec::new();
        hand_off.drain(|change| {
            changes.push(match change {
                RememberChange::Drop { key, sub } => (key.to_owned(), sub, None),
                RememberChange::Set { key, sub, value } => (key.to_owned(), sub, Some(value)),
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

    /// A window that remembers nothing has no box, though its session
    /// restored nothing, and a step pays one compare: nothing is taken.
    #[test]
    fn a_window_that_remembers_nothing_takes_nothing() {
        let mut phases = phases();
        let mut hand_off = RememberHandOff::default();
        phases.lease().restore_remembered(std::iter::empty());
        assert!(!phases.remembered_changed());
        assert!(!phases.take_remembered(&mut hand_off));
        assert!(phases.marks.commands.app.is_none(), "a box was made");
        assert!(hand_off.is_empty());
    }

    /// A claim finds the value the last run saved, by key and sub-index,
    /// and marks it claimed in this run; a second claim gives the same
    /// slot and marks nothing. Claims alone hand nothing over (a launch
    /// that changes nothing leaves the file alone); the run's first change
    /// hands every entry claimed so far, for the session to stamp this run
    /// on, and later changes hand only what changed, a later first claim
    /// among them.
    #[test]
    fn a_claim_finds_its_restored_value_and_marks_its_run() {
        let mut phases = phases();
        let mut hand_off = RememberHandOff::default();
        phases.lease().restore_remembered(restored(&[
            ("ledger.cols", 1, Remembered::Int(88), 4),
            ("ledger.split", 0, Remembered::Num(0.28), 3),
        ]));
        assert!(!phases.remembered_changed(), "the restore marked a change");
        let slot = phases.lease().remember_slot(SPLIT, 0);
        assert_eq!(phases.lease().restored(slot), Some(Remembered::Num(0.28)));
        let cols = phases.lease().remember_slot(COLS, 1);
        assert_eq!(phases.lease().restored(cols), Some(Remembered::Int(88)));
        let unseen = phases.lease().remember_slot(COLS, 2);
        assert_eq!(phases.lease().restored(unseen), None);
        assert!(
            !phases.remembered_changed(),
            "a claim alone marked a change"
        );
        assert_eq!(taken(&mut phases, &mut hand_off), None);
        assert_eq!(phases.lease().remember_slot(SPLIT, 0), slot);
        phases.lease().remember(unseen, Remembered::Int(5));
        assert_eq!(
            taken(&mut phases, &mut hand_off),
            Some(vec![
                ("ledger.cols".to_owned(), 1, Some(Some(Remembered::Int(88)))),
                (
                    "ledger.split".to_owned(),
                    0,
                    Some(Some(Remembered::Num(0.28)))
                ),
                ("ledger.cols".to_owned(), 2, Some(Some(Remembered::Int(5)))),
            ]),
            "the first change did not hand every claimed entry"
        );
        phases.lease().remember(slot, Remembered::Num(0.3));
        assert_eq!(
            taken(&mut phases, &mut hand_off),
            Some(vec![(
                "ledger.split".to_owned(),
                0,
                Some(Some(Remembered::Num(0.3)))
            )]),
            "a later change handed an entry again"
        );
        // A view mounted late, in a run that counts: its first claim is a
        // change of its own, stamped with this run.
        let late = phases.lease().remember_slot(COLS, 3);
        assert!(phases.remembered_changed(), "a late claim was not a change");
        assert_eq!(
            taken(&mut phases, &mut hand_off),
            Some(vec![("ledger.cols".to_owned(), 3, Some(None))])
        );
        assert_eq!(phases.lease().remember_slot(COLS, 3), late);
        assert!(!phases.remembered_changed(), "a second late claim");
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
        phases.lease().remember(slots[0], Remembered::Num(80.0));
        assert!(taken(&mut phases, &mut hand_off).is_some());
        phases.lease().remember(slots[1], Remembered::Num(120.0));
        assert_eq!(
            taken(&mut phases, &mut hand_off),
            Some(vec![(
                "ledger.cols".to_owned(),
                1,
                Some(Some(Remembered::Num(120.0)))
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
        phases.lease().restore_remembered(restored(&values));
        // This run claims view.9 (so it is kept), then a new key.
        let nine = phases.lease().remember_slot(RememberKey::new(names[9]), 0);
        assert_eq!(phases.lease().restored(nine), Some(Remembered::Int(9)));
        assert_eq!(taken(&mut phases, &mut hand_off), None, "a claim alone");
        let new = phases
            .lease()
            .remember_slot(RememberKey::new("ledger.tab"), 0);
        assert_eq!(new.index(), 7, "the claim did not take view.7's place");
        assert_eq!(phases.lease().restored(new), None);
        phases.lease().remember(new, Remembered::Int(2));
        assert_eq!(
            taken(&mut phases, &mut hand_off),
            Some(vec![
                ("view.7".to_owned(), 0, None),
                ("ledger.tab".to_owned(), 0, Some(Some(Remembered::Int(2)))),
                // Claimed before the run's first change: handed with it.
                ("view.9".to_owned(), 0, Some(Some(Remembered::Int(9)))),
            ])
        );
        assert_eq!(phases.lease().restored(nine), Some(Remembered::Int(9)));
    }

    /// A claim past [`CAP`] values all claimed this run is refused: a debug
    /// build panics.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "are all claimed this run")]
    fn a_claim_past_the_cap_of_claimed_values_panics() {
        let mut phases = phases();
        for sub in 0..=CAP as u16 {
            let _ = phases.lease().remember_slot(COLS, sub);
        }
    }

    /// In a release build the claim past [`CAP`] gets the refused slot: it
    /// reads nothing, a write to it is ignored, and no claimed value moves.
    #[cfg(not(debug_assertions))]
    #[test]
    fn a_claim_past_the_cap_is_refused_in_a_release_build() {
        let mut phases = phases();
        let mut hand_off = RememberHandOff::default();
        for sub in 0..CAP as u16 {
            let slot = phases.lease().remember_slot(COLS, sub);
            phases.lease().remember(slot, Remembered::Int(sub.into()));
        }
        let _ = taken(&mut phases, &mut hand_off);
        let refused = phases.lease().remember_slot(SPLIT, 0);
        assert_eq!(refused, Slot::REFUSED);
        assert_eq!(phases.lease().restored(refused), None);
        phases.lease().remember(refused, Remembered::Int(-1));
        assert!(
            !phases.remembered_changed(),
            "the refused claim or its write marked a change"
        );
        assert_eq!(taken(&mut phases, &mut hand_off), None);
        let last = phases.lease().remember_slot(COLS, CAP as u16 - 1);
        assert_eq!(
            phases.lease().restored(last),
            Some(Remembered::Int(CAP as i64 - 1))
        );
    }

    /// Test 54, the write's half (`nan_refused`): a value that is not
    /// finite is refused, a debug build panics.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "is never remembered")]
    fn a_value_not_finite_is_refused() {
        let mut phases = phases();
        let slot = phases.lease().remember_slot(SPLIT, 0);
        phases.lease().remember(slot, Remembered::Num(f64::NAN));
    }

    /// In a release build a value that is not finite is ignored: the slot
    /// keeps its value, and nothing is marked.
    #[cfg(not(debug_assertions))]
    #[test]
    fn a_value_not_finite_is_ignored_in_a_release_build() {
        let mut phases = phases();
        let mut hand_off = RememberHandOff::default();
        let slot = phases.lease().remember_slot(SPLIT, 0);
        phases.lease().remember(slot, Remembered::Num(0.28));
        let _ = taken(&mut phases, &mut hand_off);
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            phases.lease().remember(slot, Remembered::Num(value));
        }
        assert!(
            !phases.remembered_changed(),
            "a value not finite marked a change"
        );
        assert_eq!(taken(&mut phases, &mut hand_off), None);
        assert_eq!(phases.lease().restored(slot), Some(Remembered::Num(0.28)));
    }

    /// A restore of more than [`CAP`] values keeps the most recently
    /// claimed, and a value that is not finite is not restored: the session
    /// forgets both.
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
        let mut hand_off = RememberHandOff::default();
        phases.lease().restore_remembered(restored(&values));
        assert_eq!(
            taken(&mut phases, &mut hand_off),
            Some(vec![
                ("bad".to_owned(), 0, None),
                ("old.0".to_owned(), 0, None),
            ]),
            "the restore did not leave out the value not finite and the oldest"
        );
        let bad = phases.lease().remember_slot(RememberKey::new("bad"), 0);
        assert_eq!(
            phases.lease().restored(bad),
            None,
            "a value not finite was kept"
        );
        let oldest = phases.lease().remember_slot(RememberKey::new(names[0]), 0);
        assert_eq!(phases.lease().restored(oldest), None, "the oldest was kept");
    }

    /// A restore after a claim would move the values under the slots it
    /// gave: a debug build panics (a release build refuses it, below).
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "restore_remembered after a claim")]
    fn a_restore_after_a_claim_panics() {
        let mut phases = phases();
        let _ = phases.lease().remember_slot(SPLIT, 0);
        phases
            .lease()
            .restore_remembered(restored(&[("ledger.cols", 0, Remembered::Int(1), 1)]));
    }

    /// The table refuses a restore after a claim (what a release build
    /// sees): the slot it gave keeps naming its value, and the restored
    /// values are not taken.
    #[test]
    fn the_table_refuses_a_restore_after_a_claim() {
        let mut table = RememberTable::default();
        let (at, _) = table.claim(SPLIT, 0);
        let at = at.expect("room");
        assert!(table.write(at, Remembered::Num(0.5)));
        assert!(!table.restore(restored(&[
            ("ledger.cols", 0, Remembered::Int(1), 1),
            ("bad", 0, Remembered::Num(f64::NAN), 1),
        ])));
        assert_eq!(table.read(at), Some(Remembered::Num(0.5)));
        assert_eq!(table.entries.len(), 1, "the restore took its values");
        assert!(table.evicted.is_empty());
    }

    /// A write by a slot this run did not claim (another window's, or one
    /// made by hand) is refused: a debug build panics.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "not a slot this window's remember_slot gave this run")]
    fn a_write_to_a_slot_not_claimed_this_run_panics() {
        let mut phases = phases();
        phases
            .lease()
            .restore_remembered(restored(&[("ledger.cols", 0, Remembered::Int(1), 1)]));
        phases.lease().remember(Slot::at(0), Remembered::Int(2));
    }

    /// The table leaves an entry not claimed this run alone (what a
    /// release build sees): its value stays, and nothing is marked, so no
    /// value is saved under another view's key.
    #[test]
    fn the_table_ignores_a_write_to_an_entry_not_claimed_this_run() {
        let mut table = RememberTable::default();
        let _ = table.restore(restored(&[("ledger.cols", 0, Remembered::Int(1), 1)]));
        assert!(!table.write(0, Remembered::Int(2)), "the write changed it");
        assert!(!table.write(CAP + 3, Remembered::Int(2)));
        assert_eq!(table.read(0), Some(Remembered::Int(1)));
        assert_eq!(table.dirty, Bits::default(), "the write marked it");
        let (at, _) = table.claim(RememberKey::new("ledger.cols"), 0);
        assert_eq!(at, Some(0));
        assert!(table.write(0, Remembered::Int(2)), "a claimed entry");
    }

    /// A key found by its static string's address is still compared by
    /// length: a key that is the first part of another, in the same
    /// string, is its own entry.
    #[test]
    fn a_claim_tells_apart_a_key_that_starts_another() {
        let text: &'static str = Box::leak("ledger.colsx".to_owned().into_boxed_str());
        let long = RememberKey::new(text);
        let short = RememberKey::new(&text[..11]);
        let mut table = RememberTable::default();
        let (first, _) = table.claim(long, 0);
        let (second, _) = table.claim(short, 0);
        assert_ne!(first, second, "the shorter key took the longer one's entry");
        assert_eq!(table.claim(long, 0).0, first);
        assert_eq!(table.claim(short, 0).0, second);
    }

    /// A node that remembers its split: it claims and reads it at its
    /// init, and writes the next one there.
    struct Split {
        read: Option<Remembered>,
    }

    impl Body for Split {
        fn init(&mut self, cx: &mut InitCx<'_>) {
            let slot = cx.remember_slot(SPLIT, 0);
            self.read = cx.restored(slot);
            cx.remember(slot, Remembered::Num(0.5));
        }
    }

    /// A node's init claims the value the last run saved and reads it
    /// before its first Build (design 1.12 §3.8, 1.3 P1's `InitCx`), and
    /// what it writes there is taken at the step's end.
    #[test]
    fn a_nodes_init_reads_its_restored_value_before_its_first_build() {
        const SPLIT_VIEW: NodeKind = NodeKind::new(3);
        let mut phases = phases();
        let mut hand_off = RememberHandOff::default();
        phases.lease().restore_remembered(restored(&[(
            "ledger.split",
            0,
            Remembered::Num(0.28),
            2,
        )]));
        let root = phases.root();
        let node = phases
            .lease()
            .mount(
                Some(root),
                At::End,
                MountSpec::new(SPLIT_VIEW).init(),
                Split { read: None },
            )
            .expect("mounts");
        let delta = DeltaCapacity {
            arena_bytes: 4 << 10,
            segments: 8,
            runs: 8,
            edits: 8,
            ids: 8,
        };
        phases.frame(false, &mut FrameDelta::with_capacity(delta));
        assert_eq!(
            phases.body::<Split>(node).expect("the split").read,
            Some(Remembered::Num(0.28)),
            "the init did not read the restored value"
        );
        assert_eq!(
            taken(&mut phases, &mut hand_off),
            Some(vec![(
                "ledger.split".to_owned(),
                0,
                Some(Some(Remembered::Num(0.5)))
            )])
        );
    }
}
