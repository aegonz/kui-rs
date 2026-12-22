//! How a focused field answers Undo and Redo.
//!
//! - A plain [`super::TextField`] keeps its own edit history ([`History`],
//!   design 2.1 §3.3): what the user did to the text, grouped as a Mac text
//!   field groups it, undone and redone in the window's one order with the
//!   app's edits.
//! - A password field ([`super::TextField::secure`], design 2.1 D21) and
//!   [`crate::NumField`] keep none ([`Typing`]): they keep Undo while what
//!   was typed is the window's newest change, and beep.
//!
//! Who changed the text decides what a history does (design 2.1 D19): the
//! user's changes are recorded, the program's clear it. The field sees the
//! program's through [`FieldValue`]'s mark ([`Mark`]: which value it is,
//! and its count of edits, which every write moves): a mark other than the
//! one the history last saw means the text changed behind it, or another
//! value is under the field (a swap, a row moved under an index lens, a
//! value replaced whole or by a clone), and the history is dropped before
//! it records, undoes or redoes, so it never splices at stale offsets.
//! The Edit menu stops naming the typing with no key:
//! - a program's write through the field's state empties the field's
//!   report at once (`Marks::text_undo_void`, for the value it wrote: a
//!   write to a value the field showed before a rebind leaves it);
//! - any other change that marks the value's readers (a write to its cell,
//!   two states swapped and both marked) reaches the field's Paint, which
//!   reads the value, finds the mark moved, drops the history and replaces
//!   the report ([`History::behind`]).
//!
//! The next key in the field ends the history too, whichever comes first,
//! and reports it: an arrow key or Select All as an edit does
//! ([`History::dropped`]). Undo or Redo, while the menu still names the
//! typing, refuses with a beep rather than reach the app's edit behind it
//! ([`History::command`]). So it does after a bare `mem::swap` of two
//! states, which marks nothing: the screen still shows the typing then, as
//! the menu still names it. The window's report stands for the menu here:
//! each of several keys in one batch is answered by the report the one
//! before it left, as if the menu were composed between them.

use std::cell::Cell;

use kui_core::input::{Command, Handled};
use kui_core::phase::{EventCx, Lease};
use kui_core::undo::{TextUndo, Tier};
use kui_text::edit::{Applied, HistoryLimits, Recording, TextHistory, UndoKind};

use super::{FieldValue, Mark};

/// What the user typed into a focused password or number field, as one
/// change in the window's undo order. Those fields cannot reverse it, but
/// they keep Undo while the typing is the window's newest change, and beep,
/// so an Undo meant for the typing never reverses the app's last edit
/// behind the field. It reports the typing too, so the Edit menu says
/// "Undo Typing" whenever the key reaches the field, and the app's edit
/// whenever it reaches that.
///
/// Typing the app recorded, an undo edit it pushed as the field told it of
/// the change, the submit or the commit, is the app's to undo: the field
/// then passes Undo on, though it keeps the focus.
#[derive(Debug, Default)]
pub(crate) struct Typing {
    /// The typing's stamp ([`EventCx::undo_stamp`]), or none while the
    /// field holds nothing typed since it took the focus. A field without
    /// the focus holds none.
    stamp: Option<u64>,
    /// The app recorded the last change it was told of.
    recorded: bool,
    /// A composition is open, as last reported.
    composing: bool,
}

impl Typing {
    /// The user changed the text. Typing takes a stamp once, and again only
    /// after another change in the window, as it is then the newer one again
    /// (and, as any new change, voids what the hub could redo, unless the
    /// field is in a modal pop-up open over the app).
    pub(crate) fn edited(&mut self, cx: &mut EventCx<'_>) {
        if self.stamp != Some(cx.undo_mark().newest) {
            self.stamp = Some(cx.undo_stamp());
            cx.set_text_undo(self.report());
        }
    }

    /// Tell the app with `fire` what the user did: changed the text, or
    /// submitted or committed it (`typed`: it is an edit too). An app that
    /// records it has it in the window's undo order already, so the field
    /// claims nothing, and takes no stamp, which lets the app's edits of one
    /// run of typing merge.
    pub(crate) fn told(
        &mut self,
        cx: &mut EventCx<'_>,
        typed: bool,
        fire: impl FnOnce(&mut Lease<'_>),
    ) {
        let epoch = cx.undo_mark().epoch;
        fire(cx.lease());
        self.recorded = cx.undo_mark().epoch != epoch;
        if self.recorded {
            self.settled(cx);
        } else if typed {
            self.edited(cx);
        }
    }

    /// The user changed the text, and the app was not told: it holds no
    /// edit of it, whatever it recorded before.
    pub(crate) fn untold(&mut self, cx: &mut EventCx<'_>, typed: bool) {
        self.recorded = false;
        if typed {
            self.edited(cx);
        }
    }

    /// A composition was committed as it stood, which changes no text, so
    /// the app is not told. It is the app's if its last step was.
    pub(crate) fn kept(&mut self, cx: &mut EventCx<'_>) {
        if !self.recorded {
            self.edited(cx);
        }
    }

    /// Whether the field holds nothing typed, as one that takes the focus
    /// always does: the window drops what a field without it reports.
    pub(crate) const fn is_empty(&self) -> bool {
        self.stamp.is_none()
    }

    /// No typing is left that is the field's to answer for: it lost the
    /// focus, the user took it back, or the app recorded it.
    pub(crate) fn settled(&mut self, cx: &mut EventCx<'_>) {
        if self.stamp.take().is_some() {
            cx.set_text_undo(self.report());
        }
    }

    /// A composition opened or closed (`composing`): the Edit menu greys
    /// both titles while one is open, as the key then changes nothing.
    pub(crate) fn compose(&mut self, cx: &mut EventCx<'_>, composing: bool) {
        if self.composing != composing {
            self.composing = composing;
            cx.set_text_undo(self.report());
        }
    }

    /// The focused field turned into a password field: its newest group's
    /// `stamp`, or `None` when none remained (for instance after undoing
    /// all typing, dropping any redo list). Keeps Undo for `stamp` when
    /// present. Returns the field's report, which the field gives the
    /// window whether or not it holds a stamp, so a redo the history held
    /// leaves the Edit menu ([`EventCx::set_text_undo`] in an event, or
    /// `Marks::text_undo_replace` from Place).
    pub(crate) const fn hidden(&mut self, stamp: Option<u64>) -> TextUndo {
        self.stamp = stamp;
        self.recorded = false;
        self.report()
    }

    /// The field was bound to another state (a rebind): what it held is
    /// another text's.
    pub(crate) const fn rebound(&mut self) {
        self.stamp = None;
        self.recorded = false;
        self.composing = false;
    }

    /// The field stopped being a password field: its typing's stamp, for
    /// the history to keep Undo for ([`History::carry`]). Reports nothing:
    /// the history reports next.
    pub(crate) fn take(&mut self) -> Option<u64> {
        self.composing = false;
        self.stamp.take()
    }

    /// Undo or Redo (`command`) at the focused field. An open composition
    /// (`composing`) keeps both and changes nothing, so neither reverses an
    /// app's edit behind it. Otherwise the field passes them on unless it
    /// holds typing and the app has no newer change to answer with.
    pub(crate) fn command(
        &self,
        cx: &mut EventCx<'_>,
        command: Command,
        repeat: bool,
        composing: bool,
    ) -> Handled {
        if composing {
            return Handled::Yes;
        }
        if self.stamp.is_none() || cx.undo_tier(&self.report(), command) == Tier::App {
            return Handled::No;
        }
        if !repeat {
            cx.lease().beep();
        }
        Handled::Yes
    }

    /// Its report: for no value (0, which no [`FieldValue`] is), as no
    /// program's write voids a password or number field's (design 2.1
    /// D21).
    const fn report(&self) -> TextUndo {
        TextUndo {
            undo_top: self.stamp,
            redo_top: None,
            redo_epoch: 0,
            composing: self.composing,
            value: 0,
        }
    }
}

thread_local! {
    /// The storage of the history that ended last, empty, for the next field
    /// that takes the focus. A window's events run on a thread of its own, so
    /// a window has one, however many fields it has.
    ///
    /// It goes on only as a field is left ([`History::blurred`]). A field that
    /// keeps its history while another one has the focus keeps its storage
    /// too, and the other one makes its own.
    static SPARE: Cell<Option<TextHistory>> = const { Cell::new(None) };
}

/// A plain text field's edit history (design 2.1 §3.3), in the field's
/// body: the [`TextHistory`] of its value's buffer, and what ties it to the
/// window's undo order. A single-line field drops it on blur, as a Mac text
/// field's undo ends when its editing does, so only the field that has the
/// focus needs its storage: it takes it as it gains the focus and leaves it
/// to the next one ([`SPARE`]).
#[derive(Debug)]
pub(crate) struct History {
    history: TextHistory,
    /// [`FieldValue`]'s mark after the last change the history saw:
    /// another means the program changed the text behind it, or another
    /// value is under the field.
    expects: Mark,
    /// The window's epoch at the field's last undo: its redo list holds
    /// only while the epoch does.
    redo_epoch: u32,
    /// The stamp of typing the field holds from while it was a password
    /// field, which it cannot undo ([`Typing::take`]): it keeps Undo for it,
    /// and beeps, while that typing is the window's newest change. Older
    /// than every group of the history's own.
    carried: Option<u64>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            history: TextHistory::new(HistoryLimits::DEFAULT),
            expects: Mark::default(),
            redo_epoch: 0,
            carried: None,
        }
    }
}

impl History {
    /// The field took the focus with its value at `now`: the history
    /// (empty, as a blur left it) has room for a first run of typing and
    /// sees the value's mark.
    pub(crate) fn focused(&mut self, now: Now) {
        self.take_storage();
        self.expects = now.mark;
    }

    /// Go on with the storage the last field left, with room for a user who
    /// types and corrects character by character.
    fn take_storage(&mut self) {
        if !self.history.has_storage()
            && let Some(spare) = SPARE.take()
        {
            self.history = spare;
        }
        self.history.reserve_first();
    }

    /// Drop the history if the value changed behind it: `mark`, its mark
    /// now, is not the one the history saw. Whether it dropped any: the
    /// caller then reports it, as nothing else tells the window.
    #[must_use = "a dropped history must be reported, or the Edit menu keeps naming it"]
    pub(crate) fn check(&mut self, mark: Mark) -> bool {
        if mark == self.expects {
            return false;
        }
        self.expects = mark;
        let held = !self.is_empty();
        self.drop_all();
        held
    }

    /// Leave the storage to the next field that takes the focus.
    fn leave_storage(&mut self) {
        debug_assert!(self.is_empty(), "the next field would undo this one's");
        if let Some(spare) = self.history.pass_on() {
            SPARE.set(Some(spare));
        }
    }

    /// Drop the groups and the carried stamp, keeping the storage.
    fn drop_all(&mut self) {
        self.history.clear();
        self.carried = None;
    }

    /// Where the value records the user's edit of `kind`, with the window's
    /// `newest` stamp read before it, once [`Self::check`] has seen the
    /// value's mark.
    pub(crate) const fn recording(&mut self, kind: UndoKind, newest: u64) -> Recording<'_> {
        Recording {
            history: &mut self.history,
            kind,
            newest,
        }
    }

    /// The field's Paint read its value at `now`: where the value changed
    /// behind the history (a write to its cell, a marked swap: nothing told
    /// the field of it), the history is dropped, and its report, which the
    /// field gives the window from Paint (`Marks::text_undo_replace`), so
    /// the Edit menu stops naming the typing with no key. `None` when the
    /// history saw the value, or held nothing.
    pub(crate) fn behind(&mut self, now: Now) -> Option<TextUndo> {
        self.check(now.mark).then(|| self.text_undo(now.composing))
    }

    /// The user's edit found the value changed behind the history
    /// ([`Self::check`] dropped it), its value at `now`: the field reports
    /// it here, as an edit that changes no text (an arrow key, Select All)
    /// is told to no one.
    pub(crate) fn dropped(&self, cx: &mut EventCx<'_>, now: Option<Now>) {
        cx.set_text_undo(self.text_undo(now.is_some_and(|now| now.composing)));
    }

    /// The value's mark after a change the history saw.
    pub(crate) const fn saw(&mut self, mark: Mark) {
        self.expects = mark;
    }

    /// The next edit opens a group of its own: for a restore, which is one
    /// change whatever came before it, and for a caret the pointer moved.
    pub(crate) const fn seal(&mut self) {
        self.history.seal();
    }

    /// After a user's edit, or the field's own undo or redo, and after the
    /// app was told of it (`fire`, run here, when the text changed and the
    /// field has `on_change`): an app that recorded it (the window's epoch
    /// moved while it ran) owns the text's history now, so the field's is
    /// dropped, and so does an app that wrote the text as it was told;
    /// otherwise, with `stamp`, a group the edit opened takes the window's
    /// next stamp (a new change, which voids the app's redo list). Then the
    /// field reports, with the value as `now` reads it after the app ran.
    pub(crate) fn told(
        &mut self,
        cx: &mut EventCx<'_>,
        stamp: bool,
        fire: Option<impl FnOnce(&mut Lease<'_>)>,
        now: impl Fn(&Lease<'_>) -> Option<Now>,
    ) {
        let epoch = cx.undo_mark().epoch;
        if let Some(fire) = fire {
            fire(cx.lease());
        }
        let now = now(cx.lease());
        let wrote = now.is_some_and(|now| now.mark != self.expects);
        if cx.undo_mark().epoch != epoch || wrote {
            self.drop_all();
        } else if stamp && self.history.wants_stamp() {
            self.history.set_stamp(cx.undo_stamp());
        }
        if let Some(now) = now {
            self.expects = now.mark;
            cx.set_text_undo(self.text_undo(now.composing));
        }
    }

    /// Who answers Undo or Redo (`command`) at the field, its value at
    /// `now`: what changed behind the history is dropped first, and so is
    /// a redo list the window moved past (a newer change since the field's
    /// undo), then the window says which tier answers
    /// (`EventCx::undo_tier`), with the report it holds now. Where the menu
    /// named the field's typing ([`EventCx::text_undo_held`]) and the field
    /// can no longer answer (its value changed behind it, and neither its
    /// Paint nor a key saw it before this one), the field refuses: the key
    /// does nothing the menu did not name.
    pub(crate) fn answers(&mut self, cx: &mut EventCx<'_>, command: Command, now: Now) -> Who {
        let held = cx.text_undo_held();
        let named = cx.undo_tier(&held, command) == Tier::Field;
        let _ = self.check(now.mark); // reported below, dropped or not
        if self.redo_epoch != cx.undo_mark().epoch {
            self.history.forget_redo();
        }
        let report = self.text_undo(now.composing);
        cx.set_text_undo(report);
        if cx.undo_tier(&report, command) == Tier::Field {
            Who::Field
        } else if named {
            Who::Refused
        } else {
            Who::Other
        }
    }

    /// Undo or Redo (`command`) at the focused field, its value at `now`.
    /// During a composition it keeps both and changes nothing. Otherwise,
    /// where the field answers ([`Self::answers`]), `apply` runs the
    /// history on the value and returns what it did and the value's mark
    /// after; elsewhere the command passes on. Where the field answers but
    /// cannot undo (typing carried from a password field, or a group the
    /// text no longer holds), it refuses: the Edit menu named the field's
    /// typing, so the key does nothing else.
    pub(crate) fn command(
        &mut self,
        cx: &mut EventCx<'_>,
        command: Command,
        now: Now,
        apply: impl FnOnce(&mut EventCx<'_>, &mut TextHistory) -> Option<(Applied, Mark)>,
    ) -> Answer {
        if now.composing {
            return Answer::Kept;
        }
        match self.answers(cx, command, now) {
            Who::Field => {}
            Who::Refused => return Answer::Refused,
            Who::Other => return Answer::Passed,
        }
        let tops = self.history.tops();
        let own = if command == Command::Undo {
            tops.undo.is_some()
        } else {
            tops.redo.is_some()
        };
        if !own {
            // The carried typing: the field keeps Undo for it.
            return Answer::Refused;
        }
        let epoch = cx.undo_mark().epoch;
        let Some((applied, mark)) = apply(cx, &mut self.history) else {
            // The text no longer held what the group did: the history
            // cleared itself.
            self.carried = None;
            cx.set_text_undo(self.text_undo(false));
            return Answer::Refused;
        };
        self.expects = mark;
        if command == Command::Undo {
            self.redo_epoch = epoch;
        }
        cx.set_text_undo(self.text_undo(false));
        Answer::Applied(applied)
    }

    /// The field stopped being a password field, with typing in it that is
    /// the window's to order (`stamp`, [`Typing::take`]), its value at
    /// `now`: the history is empty (a password field keeps none) and keeps
    /// Undo for that typing ([`Self::command`]).
    pub(crate) fn carry(&mut self, cx: &mut EventCx<'_>, stamp: Option<u64>, now: Now) {
        self.drop_all();
        // As a field that takes the focus: a password field held none.
        self.take_storage();
        self.expects = now.mark;
        self.carried = stamp;
        cx.set_text_undo(self.text_undo(now.composing));
    }

    /// The field turned into a password field: its newest group's stamp,
    /// for [`Typing::hidden`], and a fresh history in place of this one,
    /// whose storage held what was typed.
    pub(crate) fn hide(&mut self) -> Option<u64> {
        let tops = self.history.tops();
        let stamp = tops.undo.and_then(|top| top.stamp).or(self.carried);
        *self = Self::default();
        stamp
    }

    /// The field lost the focus: a single-line field's history ends with
    /// its editing, and the field reports the history emptied, if it held
    /// anything, in its `FocusLost`, so the window holds no stale report
    /// for it when it takes the focus again.
    pub(crate) fn blurred(&mut self, cx: &mut EventCx<'_>) {
        if !self.is_empty() {
            self.drop_all();
            cx.set_text_undo(self.text_undo(false));
        }
        self.leave_storage();
    }

    /// The field was bound to another state (a rebind): what it held is
    /// another text's.
    pub(crate) fn rebound(&mut self) {
        self.drop_all();
    }

    /// Whether the history holds nothing: a field that takes the focus
    /// always holds nothing.
    pub(crate) fn is_empty(&self) -> bool {
        self.history.is_empty() && self.carried.is_none()
    }

    /// Its report, for the value it last saw. With nothing to answer for,
    /// the empty one, whatever the value or the last redo's epoch: the
    /// window compares reports whole, and one empty report over another
    /// must not compose the menu again.
    fn text_undo(&self, composing: bool) -> TextUndo {
        let tops = self.history.tops();
        let undo_top = tops.undo.and_then(|top| top.stamp).or(self.carried);
        let redo_top = tops.redo.and_then(|top| top.stamp);
        if undo_top.is_none() && redo_top.is_none() && !composing {
            return TextUndo::default();
        }
        TextUndo {
            undo_top,
            redo_top,
            redo_epoch: self.redo_epoch,
            composing,
            value: self.expects.instance,
        }
    }
}

/// A field's value as [`History`] reads it: its mark, and whether a
/// composition is open.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Now {
    pub(crate) mark: Mark,
    pub(crate) composing: bool,
}

impl Now {
    pub(crate) fn of(value: &FieldValue) -> Self {
        Self {
            mark: value.mark(),
            composing: value.buffer().marked().is_some(),
        }
    }
}

/// Who answers Undo or Redo at a plain field ([`History::answers`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Who {
    /// The field: it undoes or redoes one of its groups, or refuses.
    Field,
    /// The app's edit, or none (a beep): the command passes on.
    Other,
    /// The Edit menu named the field's typing, which the field no longer
    /// holds: the command is taken, with a beep.
    Refused,
}

/// How the field answered Undo or Redo ([`History::command`]).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Answer {
    /// A composition is open: the command changed nothing, and is taken.
    Kept,
    /// Another tier answers (or none does): the command passes on.
    Passed,
    /// The field undid or redid one of its groups.
    Applied(Applied),
    /// The Edit menu named the field's typing, but the field cannot undo
    /// it: the command is taken, with a beep, and changes nothing.
    Refused,
}

#[cfg(test)]
mod tests {
    use super::{History, Mark, SPARE, TextUndo};

    /// The history's storage goes from field to field with the focus. One
    /// that held what was typed before its field became a password field is
    /// freed, and goes to no other.
    #[test]
    fn the_storage_goes_on_but_not_a_password_fields() {
        let mut first = History::default();
        assert!(!first.history.has_storage(), "until it has the focus");
        first.take_storage();
        first.leave_storage();
        assert!(!first.history.has_storage());
        let spare = || SPARE.replace(None).is_some();
        assert!(spare(), "it waits for the next field");

        first.take_storage();
        let _ = first.hide();
        first.leave_storage();
        assert!(!spare());
    }

    /// With nothing to answer for, a field's report is the empty one,
    /// whatever value it saw and whenever it last undid, so it composes no
    /// menu again over another empty report. An open composition still
    /// greys the menu, for the value it is in.
    #[test]
    fn a_history_that_holds_nothing_gives_the_empty_report() {
        let mut history = History::default();
        history.saw(Mark {
            instance: 7,
            edits: 3,
        });
        history.redo_epoch = 5;
        assert_eq!(history.text_undo(false), TextUndo::default());
        let composing = history.text_undo(true);
        assert!(composing.composing);
        assert_eq!(composing.value, 7);
    }
}
