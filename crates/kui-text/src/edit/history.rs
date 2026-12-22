//! One edit buffer's undo history: the user's changes, grouped as a Mac
//! text view groups them, bounded, with no allocation per keystroke once it
//! has grown to its high-water mark.
//!
//! - **Records.** Each group is one splice: where, the bytes it removed and
//!   the bytes it inserted, both kept in one byte arena, and the selection
//!   before and after it. A typing run extends its group's inserted bytes,
//!   and a Backspace or Forward Delete run its removed bytes, so a run of
//!   any length is one record, and its undo is one splice. A Backspace's
//!   bytes come before its run's in the text, so it keeps them reversed
//!   after the run's, a cost of its own bytes whatever the run's length;
//!   the run's undo puts them in the text's order once.
//! - **Groups.** A typed insert at the caret joins the typing group before
//!   it; a delete next to the deletes before it, the same way, joins
//!   theirs. A paste or a cut is a group of its own. A caret move, a
//!   selection change or [`TextHistory::seal`] (a focus change) ends the
//!   open group, and so does a group stamped other than the window's
//!   newest stamp: an undo step of the app's came in between.
//! - **Stamps.** The history keeps the window's stamps but takes none: the
//!   widget stamps each new group ([`TextHistory::wants_stamp`],
//!   [`TextHistory::set_stamp`]) once it has told the app of the change.
//! - **Compositions.** An input method's composition is one change, kept
//!   from the first marked text to the commit or the cancel, whatever its
//!   steps replace inside its marked text. Its steps record nothing, ask
//!   for no stamp and keep what could be redone. A cancel restores the
//!   text, so it records nothing, unless the composition began over a
//!   selection, whose deletion it then records. A step that splices
//!   outside the marked text ends the composition as typed and begins
//!   another.
//! - **Bounds.** Past [`HistoryLimits`], the oldest groups go first. Their
//!   bytes become a dead prefix of the arena, moved out by one copy of the
//!   live bytes once it reaches half the arena: on average a constant cost
//!   per byte recorded, though the one edit that moves it copies up to the
//!   byte limit.
//! - **Undo** puts back the removed bytes and the selection before;
//!   **redo** the inserted bytes and the selection after. Each checks that
//!   the text still holds what it replaces and clears the history if not:
//!   a stale history never splices at a wrong offset.

use std::collections::VecDeque;
use std::ops::Range;

use super::{Applied, CaretMap, Edit, EditBuffer, Selection, Splices, to_u32};

#[cfg(test)]
mod tests;

/// What kind of edit a group holds: what may join it, and what an Edit
/// menu calls it.
///
/// A composition's group is [`Self::Typing`] (or [`Self::Delete`], for a
/// cancel that deleted a selection) whatever kind its steps were recorded
/// as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoKind {
    /// Typed text and committed compositions: a run at the caret is one
    /// group.
    Typing,
    /// Backspace or Forward Delete: a run the same way is one group.
    Delete,
    /// A paste: a group of its own.
    Paste,
    /// A cut: a group of its own.
    Cut,
}

/// How much a [`TextHistory`] keeps before it drops its oldest groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryLimits {
    /// The most groups (at least one is kept).
    pub groups: u16,
    /// The most bytes of removed and inserted text. The newest group is
    /// kept whatever its size.
    pub bytes: u32,
}

impl HistoryLimits {
    /// 256 groups or 1 MiB.
    pub const DEFAULT: Self = Self {
        groups: 256,
        bytes: 1 << 20,
    };

    /// The most groups, and the bytes that as many edits of one character
    /// need in the arena: its dead prefix moves out once it is half
    /// ([`TextHistory::evict`]), after the next edit's bytes went in.
    fn first_room(self) -> (usize, usize) {
        let groups = usize::from(self.groups.max(1));
        (groups, (2 * groups + 1) * char::MAX.len_utf8())
    }
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Where [`EditBuffer::apply_recorded`] keeps an edit: the history, what
/// kind of edit it is, and the window's newest undo stamp as read before
/// the edit.
#[derive(Debug)]
pub struct Recording<'a> {
    /// The buffer's history.
    pub history: &'a mut TextHistory,
    /// What kind of edit the user made.
    pub kind: UndoKind,
    /// The window's newest stamp: the open group takes the edit only while
    /// its own stamp is this one.
    pub newest: u64,
}

/// One end of a history: the group an undo or a redo would reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Top {
    /// Its stamp, once the widget has set it.
    pub stamp: Option<u64>,
    /// What it holds.
    pub kind: UndoKind,
}

/// Both ends of a history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Tops {
    /// What an undo would undo.
    pub undo: Option<Top>,
    /// What a redo would redo.
    pub redo: Option<Top>,
}

/// One group: one splice.
#[derive(Clone, Copy, Debug)]
struct Entry {
    /// Where the splice starts in the text, in bytes.
    at: u32,
    /// Where its bytes start in the arena: the removed, then the inserted.
    bytes: u32,
    removed: u32,
    inserted: u32,
    /// The selection before and after, anchor then head.
    before: [u32; 2],
    after: [u32; 2],
    kind: UndoKind,
    stamp: Option<u64>,
    /// The bytes at the end of the removed ones that a Backspace run added
    /// out of order: each Backspace's reversed, newest last, so reversed
    /// as one they read in the text's order, and they go before the rest.
    /// Zero once the group's undo has [settled](TextHistory::settle) it.
    reversed: u32,
}

impl Entry {
    fn removed_bytes(&self) -> Range<usize> {
        let start = self.bytes as usize;
        start..start + self.removed as usize
    }

    fn inserted_bytes(&self) -> Range<usize> {
        let start = self.bytes as usize + self.removed as usize;
        start..start + self.inserted as usize
    }

    const fn end(&self) -> usize {
        self.bytes as usize + self.removed as usize + self.inserted as usize
    }
}

/// What may still join the newest group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Joins {
    /// A typed insert at its end.
    Insert,
    /// A delete just before it.
    Backward,
    /// A delete where it is.
    Forward,
    /// A delete either way: the group deleted a selection.
    Either,
}

/// An open composition: the span of the text it occupies now, and the
/// bytes it replaced when it began (the arena's tail).
#[derive(Clone, Copy, Debug)]
struct Pending {
    start: usize,
    end: usize,
    bytes: usize,
    removed: usize,
    before: [u32; 2],
}

/// A splice copied into the arena's tail: where, and how many bytes it
/// removed and inserted.
#[derive(Clone, Copy, Debug)]
struct Copied {
    at: usize,
    bytes: usize,
    removed: usize,
    inserted: usize,
}

impl Copied {
    const fn len(&self) -> usize {
        self.removed + self.inserted
    }
}

/// One edit buffer's undo history: its changes grouped as a Mac text view
/// groups them, bounded by [`HistoryLimits`], with no allocation per
/// keystroke once it has grown.
///
/// Every change to the buffer's text goes through
/// [`EditBuffer::apply_recorded`], or the holder clears the history after
/// it: an undo checks only the bytes at its own group's offset, a net for
/// a missed change, not a proof.
///
/// It allocates nothing until [`Self::reserve_first`] or its first record,
/// and keeps its capacity through [`Self::clear`].
#[derive(Debug, Default)]
pub struct TextHistory {
    /// Every group's bytes, in order, after a dead prefix.
    arena: Vec<u8>,
    /// Bytes at the arena's start that no group uses any more.
    dead: usize,
    /// The groups, oldest first; the last `redo` are undone.
    entries: VecDeque<Entry>,
    redo: usize,
    /// What may join the newest group; `None` once it is sealed.
    open: Option<Joins>,
    composing: Option<Pending>,
    limits: HistoryLimits,
}

impl TextHistory {
    /// An empty history kept to `limits`. It allocates nothing.
    pub const fn new(limits: HistoryLimits) -> Self {
        Self {
            arena: Vec::new(),
            dead: 0,
            entries: VecDeque::new(),
            redo: 0,
            open: None,
            composing: None,
            limits,
        }
    }

    /// Reserve room for every group its limits let it keep, and for the
    /// bytes of as many edits of one character: about 16 KiB with
    /// [`HistoryLimits::DEFAULT`]. A user who types and corrects one
    /// character at a time makes a group with each: the history never grows
    /// after this for them, however many there are, and only for longer runs
    /// and pastes. A history that has the room allocates nothing.
    pub fn reserve_first(&mut self) {
        let (groups, bytes) = self.limits.first_room();
        self.arena.reserve(bytes.saturating_sub(self.arena.len()));
        self.entries
            .reserve(groups.saturating_sub(self.entries.len()));
    }

    /// Whether it has any storage.
    pub fn has_storage(&self) -> bool {
        self.arena.capacity() > 0 || self.entries.capacity() > 0
    }

    /// End this history and pass its storage on to another text's: an empty
    /// history, with what was typed here overwritten. `None` when it has no
    /// storage, or when a long text made it grow far past
    /// [`Self::reserve_first`]'s room: that is freed.
    pub fn pass_on(&mut self) -> Option<Self> {
        let mut spent = std::mem::replace(self, Self::new(self.limits));
        let (_, bytes) = spent.limits.first_room();
        if !spent.has_storage() || spent.arena.capacity() > 8 * bytes {
            return None;
        }
        spent.clear();
        // Bytes past the arena's end are earlier typing, so all of it.
        spent.arena.resize(spent.arena.capacity(), 0);
        spent.arena.clear();
        Some(spent)
    }

    /// Whether the newest group was opened by a recorded edit and has no
    /// stamp yet.
    pub fn wants_stamp(&self) -> bool {
        self.top().is_some_and(|entry| entry.stamp.is_none())
    }

    /// Stamp the groups recorded since the last stamp: the newest, and one
    /// a composition ended in the same edit.
    pub fn set_stamp(&mut self, stamp: u64) {
        let done = self.entries.len() - self.redo;
        for entry in self.entries.range_mut(..done).rev() {
            if entry.stamp.is_some() {
                break;
            }
            entry.stamp = Some(stamp);
        }
    }

    /// End the open group: the next edit opens its own. For a caret move,
    /// a selection change or a focus change the history did not see.
    pub const fn seal(&mut self) {
        self.open = None;
    }

    /// Undo the newest group into `buffer`: its removed bytes back, and the
    /// selection before it. `None` with nothing to undo, during a
    /// composition, or when the text no longer holds what the group
    /// inserted (the history is then cleared).
    ///
    /// It takes no caret map, unlike [`EditBuffer::apply`]: the selection
    /// it puts back was a caret of exactly the text it puts back (the
    /// group kept it as offsets when the map placed it), and it splices
    /// only where the text still holds what it replaces.
    pub fn undo(&mut self, buffer: &mut EditBuffer) -> Option<Applied> {
        if self.composing.is_some() || buffer.marked.is_some() {
            return None;
        }
        let index = self.entries.len().checked_sub(self.redo + 1)?;
        self.settle(index);
        let entry = self.entries[index];
        let applied = self.swap(
            buffer,
            entry.at as usize,
            entry.inserted_bytes(),
            entry.removed_bytes(),
            entry.before,
        )?;
        self.redo += 1;
        self.open = None;
        Some(applied)
    }

    /// Redo the newest undone group into `buffer`: its inserted bytes back,
    /// and the selection after it. `None` as [`Self::undo`], and with no
    /// caret map for the same reason.
    pub fn redo(&mut self, buffer: &mut EditBuffer) -> Option<Applied> {
        if self.redo == 0 || self.composing.is_some() || buffer.marked.is_some() {
            return None;
        }
        let entry = self.entries[self.entries.len() - self.redo];
        let applied = self.swap(
            buffer,
            entry.at as usize,
            entry.removed_bytes(),
            entry.inserted_bytes(),
            entry.after,
        )?;
        self.redo -= 1;
        self.open = None;
        Some(applied)
    }

    /// The groups an undo and a redo would reach.
    pub fn tops(&self) -> Tops {
        let top = |entry: &Entry| Top {
            stamp: entry.stamp,
            kind: entry.kind,
        };
        Tops {
            undo: self.top().map(top),
            redo: self.entries.get(self.entries.len() - self.redo).map(top),
        }
    }

    /// Drop the undone groups, as a new change does: for a widget whose
    /// redo no longer holds (the window took a newer change since the
    /// undo). Nothing during a composition, whose bytes follow theirs.
    pub fn forget_redo(&mut self) {
        if self.redo == 0 || self.composing.is_some() {
            return;
        }
        let first = self.entries.len() - self.redo;
        let keep = self.entries[first].bytes as usize;
        self.entries.truncate(first);
        self.redo = 0;
        self.arena.truncate(keep);
    }

    /// Whether it holds no group and no open composition.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.composing.is_none()
    }

    /// Forget everything, keeping the capacity.
    pub fn clear(&mut self) {
        self.arena.clear();
        self.dead = 0;
        self.entries.clear();
        self.redo = 0;
        self.open = None;
        self.composing = None;
    }

    /// The group an undo would reach.
    fn top(&self) -> Option<&Entry> {
        self.entries
            .get(self.entries.len().checked_sub(self.redo + 1)?)
    }

    /// Apply `edit` to `buffer` and keep its change (`apply_recorded`).
    pub(super) fn recorded(
        &mut self,
        buffer: &mut EditBuffer,
        edit: Edit<'_>,
        map: &(impl CaretMap + ?Sized),
        kind: UndoKind,
        newest: u64,
    ) -> Applied {
        // A composition the history did not see begin (it was cleared
        // during it, or the composition began through `apply`): its marked
        // text was never the user's, so nothing is kept until the mark is
        // gone, and a change to the text leaves no stale group behind.
        if self.composing.is_none() && buffer.marked.is_some() {
            let applied = buffer.apply_to(edit, map, &mut ());
            if applied.text {
                self.clear();
            }
            return applied;
        }
        // An edit other than an insert or a composition step commits the
        // composition as it stands before it acts.
        if let Some(pending) = self.composing
            && !matches!(edit, Edit::Insert { .. } | Edit::SetMarked { .. })
        {
            let end = to_u32(pending.end);
            self.finish(buffer.text(), [end, end], newest);
        }
        let before = buffer.selection();
        let mut sink = Sink {
            history: self,
            newest,
            copied: None,
        };
        let applied = buffer.apply_to(edit, map, &mut sink);
        let copied = sink.copied;
        let after = selection(buffer.selection());
        match (copied, buffer.marked()) {
            // The splice began a composition (or began one anew).
            (Some(copied), Some(_)) => self.begin(copied, before),
            (Some(copied), None) if applied.text => {
                self.commit(copied, kind, selection(before), after, newest, true);
            }
            // A splice that changed nothing.
            (Some(copied), None) => self.arena.truncate(copied.bytes),
            // The composition ended inside its own span: a commit in place,
            // a cancel.
            (None, None) if self.composing.is_some() => self.finish(buffer.text(), after, newest),
            (None, _) if applied.selection && !applied.text && self.composing.is_none() => {
                self.seal();
            }
            (None, _) => {}
        }
        applied
    }

    /// A splice that began a composition: keep the bytes it removed, not
    /// its marked text. What could be redone stays until the composition
    /// ends as a change: its bytes stay before the pending record's.
    fn begin(&mut self, copied: Copied, before: Selection) {
        self.arena.truncate(copied.bytes + copied.removed);
        self.composing = Some(Pending {
            start: copied.at,
            end: copied.at + copied.inserted,
            bytes: copied.bytes,
            removed: copied.removed,
            before: selection(before),
        });
    }

    /// End the open composition with its span of `text` as committed: one
    /// typing change, or the deletion of what it began over when it was
    /// cancelled, or nothing when the text is as it was.
    fn finish(&mut self, text: &str, after: [u32; 2], newest: u64) {
        let Some(pending) = self.composing.take() else {
            return;
        };
        let Some(kept) = text.get(pending.start..pending.end) else {
            self.clear();
            return;
        };
        let removed = pending.bytes..pending.bytes + pending.removed;
        if self.arena.len() != removed.end {
            self.clear();
            return;
        }
        if self.arena[removed] == *kept.as_bytes() {
            self.arena.truncate(pending.bytes);
            return;
        }
        self.arena.extend_from_slice(kept.as_bytes());
        let copied = Copied {
            at: pending.start,
            bytes: pending.bytes,
            removed: pending.removed,
            inserted: kept.len(),
        };
        if kept.is_empty() {
            self.commit(
                copied,
                UndoKind::Delete,
                pending.before,
                after,
                newest,
                false,
            );
        } else {
            self.commit(
                copied,
                UndoKind::Typing,
                pending.before,
                after,
                newest,
                true,
            );
        }
    }

    /// Keep `copied`, an edit of `kind`: in the open group when it may
    /// join it (`joins`), else as a new group.
    fn commit(
        &mut self,
        mut copied: Copied,
        kind: UndoKind,
        before: [u32; 2],
        after: [u32; 2],
        newest: u64,
        joins: bool,
    ) {
        self.drop_redo(&mut copied);
        if !(joins && self.join(copied, kind, before, after, newest)) {
            // Make room first, so the deque never grows past the limit.
            if self.entries.len() >= usize::from(self.limits.groups.max(1)) {
                self.drop_oldest();
            }
            self.entries.push_back(Entry {
                at: to_u32(copied.at),
                bytes: to_u32(copied.bytes),
                removed: to_u32(copied.removed),
                inserted: to_u32(copied.inserted),
                before,
                after,
                kind,
                stamp: None,
                reversed: 0,
            });
            self.open = if joins {
                opens(kind, copied, before)
            } else {
                None
            };
        }
        self.evict();
    }

    /// Join `copied` to the newest group, when the group is open to it,
    /// is stamped `newest`, and `copied` continues it from where it left
    /// the caret.
    fn join(
        &mut self,
        copied: Copied,
        kind: UndoKind,
        before: [u32; 2],
        after: [u32; 2],
        newest: u64,
    ) -> bool {
        let Some(open) = self.open else {
            return false;
        };
        let Some(top) = self.entries.back_mut() else {
            return false;
        };
        let caret = before[0] == before[1];
        let at = before[0] as usize;
        if !caret || top.kind != kind || top.stamp != Some(newest) || top.end() != copied.bytes {
            return false;
        }
        let top_at = top.at as usize;
        match (kind, open) {
            (UndoKind::Typing, Joins::Insert)
                if copied.removed == 0
                    && copied.at == at
                    && at == top_at + top.inserted as usize =>
            {
                top.inserted = to_u32(top.inserted as usize + copied.inserted);
            }
            (UndoKind::Delete, Joins::Backward | Joins::Either)
                if copied.inserted == 0
                    && top.inserted == 0
                    && at == top_at
                    && copied.at + copied.removed == top_at =>
            {
                // Its bytes come before the run's: kept reversed after
                // them, they cost their own length, not the run's.
                self.arena[copied.bytes..copied.bytes + copied.removed].reverse();
                top.at = to_u32(copied.at);
                top.removed = to_u32(top.removed as usize + copied.removed);
                top.reversed = to_u32(top.reversed as usize + copied.removed);
                self.open = Some(Joins::Backward);
            }
            (UndoKind::Delete, Joins::Forward | Joins::Either)
                if copied.inserted == 0 && top.inserted == 0 && at == top_at && copied.at == at =>
            {
                // A run that took a Backspace is open only to Backspaces.
                debug_assert_eq!(top.reversed, 0);
                top.removed = to_u32(top.removed as usize + copied.removed);
                self.open = Some(Joins::Forward);
            }
            _ => return false,
        }
        top.after = after;
        true
    }

    /// Put the group at `index`'s removed bytes in the text's order, before
    /// its undo: a Backspace run kept its newer bytes reversed after its
    /// first ones, so one reversal orders them and one rotation puts them
    /// first. A cost of the group's length, once, as its undo's splice.
    fn settle(&mut self, index: usize) {
        let entry = &mut self.entries[index];
        let reversed = entry.reversed as usize;
        if reversed == 0 {
            return;
        }
        entry.reversed = 0;
        let removed = entry.removed_bytes();
        self.arena[removed.end - reversed..removed.end].reverse();
        self.arena[removed].rotate_right(reversed);
    }

    /// Drop the undone groups: a new change makes their redo meaningless.
    /// `copied`, at the arena's tail, moves down to where they began.
    fn drop_redo(&mut self, copied: &mut Copied) {
        if self.redo == 0 {
            return;
        }
        let first = self.entries.len() - self.redo;
        let keep = self.entries[first].bytes as usize;
        self.entries.truncate(first);
        self.redo = 0;
        let len = copied.len();
        self.arena
            .copy_within(copied.bytes..copied.bytes + len, keep);
        copied.bytes = keep;
        self.arena.truncate(keep + len);
    }

    /// Drop the oldest group: its bytes join the dead prefix.
    fn drop_oldest(&mut self) {
        if let Some(oldest) = self.entries.pop_front() {
            self.dead = oldest.end();
        }
    }

    /// Drop the oldest groups past the byte limit, keeping the newest (the
    /// group limit holds as each group is pushed); move the dead prefix out
    /// once it reaches half the arena.
    fn evict(&mut self) {
        let bytes = self.limits.bytes as usize;
        while self.entries.len() > 1 && self.arena.len() - self.dead > bytes {
            self.drop_oldest();
        }
        if self.dead > 0 && self.dead * 2 >= self.arena.len() {
            let dead = self.dead;
            self.arena.copy_within(dead.., 0);
            self.arena.truncate(self.arena.len() - dead);
            let shift = to_u32(dead);
            for entry in &mut self.entries {
                entry.bytes -= shift;
            }
            if let Some(pending) = &mut self.composing {
                pending.bytes -= dead;
            }
            self.dead = 0;
        }
    }

    /// Replace the bytes `now` (arena) at `at` in `buffer` with `then`
    /// (arena), and select `select`; or clear the history, when the text no
    /// longer holds `now` there.
    fn swap(
        &mut self,
        buffer: &mut EditBuffer,
        at: usize,
        now: Range<usize>,
        then: Range<usize>,
        select: [u32; 2],
    ) -> Option<Applied> {
        let before = buffer.selection;
        let swapped = match (
            std::str::from_utf8(&self.arena[now]),
            std::str::from_utf8(&self.arena[then]),
        ) {
            (Ok(now), Ok(then)) if buffer.text.get(at..at + now.len()) == Some(now) => {
                Some(buffer.splice(at..at + now.len(), then, &mut ()))
            }
            _ => None,
        };
        let Some(change) = swapped else {
            self.clear();
            return None;
        };
        buffer.selection = buffer.snapped(select[0] as usize, select[1] as usize);
        buffer.refresh_marks();
        Some(Applied {
            text: change.is_some(),
            selection: buffer.selection != before,
            change,
            ..Applied::default()
        })
    }
}

/// What may join a new group of `kind` that `copied` opened from the
/// selection `before`.
const fn opens(kind: UndoKind, copied: Copied, before: [u32; 2]) -> Option<Joins> {
    let caret = before[0] as usize;
    match kind {
        UndoKind::Typing => Some(Joins::Insert),
        UndoKind::Delete if before[0] != before[1] => Some(Joins::Either),
        UndoKind::Delete if caret == copied.at + copied.removed => Some(Joins::Backward),
        UndoKind::Delete if caret == copied.at => Some(Joins::Forward),
        _ => None,
    }
}

fn selection(selection: Selection) -> [u32; 2] {
    [to_u32(selection.anchor), to_u32(selection.head)]
}

/// The history's side of a recording apply: it sees the splice before its
/// bytes move.
struct Sink<'h> {
    history: &'h mut TextHistory,
    newest: u64,
    /// The splice, copied, unless the open composition took it.
    copied: Option<Copied>,
}

impl Splices for Sink<'_> {
    fn splice(&mut self, text: &str, range: Range<usize>, with: &str) {
        let history = &mut *self.history;
        if let Some(pending) = history.composing {
            // A step inside the composition's span changes the span only.
            if pending.start <= range.start && range.end <= pending.end {
                history.composing = Some(Pending {
                    end: pending.end - range.len() + with.len(),
                    ..pending
                });
                return;
            }
            // One that reaches outside it ends it as it stands, and is a
            // change of its own.
            let end = to_u32(pending.end);
            history.finish(text, [end, end], self.newest);
        }
        let bytes = history.arena.len();
        history
            .arena
            .extend_from_slice(text[range.clone()].as_bytes());
        history.arena.extend_from_slice(with.as_bytes());
        self.copied = Some(Copied {
            at: range.start,
            bytes,
            removed: range.len(),
            inserted: with.len(),
        });
    }
}
