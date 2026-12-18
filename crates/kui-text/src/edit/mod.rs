//! The edit buffer: one text field's text, selection and marked text, and
//! the edits that change them.
//!
//! The buffer is the whole editing model of a text field, with or without
//! an input method, and it is headless. It applies [`Edit`]s and nothing
//! else. A key's [`TextCommand`] becomes an edit through
//! [`Edit::from_command`]; an input method's text arrives as
//! [`Edit::SetMarked`], [`Edit::Insert`] and [`Edit::Unmark`].
//!
//! **Positions.** The text is UTF-8, and every position is a byte offset.
//! - The selection (an anchor and a head) sits on extended grapheme
//!   boundaries, re-snapped after every edit, because an inserted
//!   combining mark or joiner can join a neighbour.
//! - Marked text and a selection inside it sit on scalar-value boundaries
//!   instead. Otherwise a combining mark marked after a committed base
//!   letter would pull the letter into the mark, and a cancel would delete
//!   it.
//! - The host's text system counts in UTF-16 units ([`Utf16Range`]). The
//!   buffer keeps the text's UTF-16 length and a few (byte, unit)
//!   bookmarks, at the anchor, the head and the marked ends, so a
//!   conversion walks from the nearest bookmark, never the whole text.
//!
//! **What the string alone cannot say** comes from a [`CaretMap`]: which
//! way the screen's left goes, and where a wrapped line starts and ends.
//! The text engine's shaped run answers those. For one left-to-right line,
//! [`PlainLine`] does. **Where platforms differ**, an [`EditBehavior`]
//! says which way the buffer goes.
//!
//! **Undo.** Each edit makes at most one splice and says which
//! ([`Applied::change`]). [`EditBuffer::apply_recorded`] also keeps it in a
//! [`TextHistory`], which can undo and redo it.

use std::borrow::Cow;
use std::ops::Range;

use kui_types::{EditDirection, EditUnit, MarkedClause, TextCommand, Utf16Range};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use crate::separators::is_unsplit_paragraph_separator;

mod history;
pub use history::{HistoryLimits, Recording, TextHistory, Top, Tops, UndoKind};

#[cfg(test)]
mod tests;
mod units;

pub use units::{Unit, span_units, unit_at};
use units::{word_end_after, word_start_before};

/// The selection: an anchor, where it began, and a head, where it ends and
/// the caret is. Both are byte offsets; when they are equal, it is a caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Selection {
    /// Where the selection began. A Shift move keeps it, except where
    /// [`EditBehavior`] grows the selection to a boundary.
    pub anchor: usize,
    /// Where it ends: the caret.
    pub head: usize,
}

impl Selection {
    /// A caret at `at`.
    pub const fn caret(at: usize) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }

    /// Whether it selects nothing.
    pub const fn is_caret(self) -> bool {
        self.anchor == self.head
    }

    /// Its bytes, from the earlier end to the later.
    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

/// One change to an [`EditBuffer`].
///
/// Ranges from the host's text system are UTF-16 and absolute. A non-empty
/// range that splits a surrogate pair or a grapheme grows outward; an empty
/// range snaps back to a grapheme boundary and stays empty, so an
/// insertion never becomes a deletion. An end inside marked text rounds to
/// a scalar only, so it never pulls committed text into the mark. More
/// edits may be added, so a match outside this crate needs a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Edit<'a> {
    /// Insert `text` in place of `replace`, else of the marked text, else
    /// of the selection, and leave the caret after it. It always clears
    /// the mark: committing marked text is an insert in its place.
    Insert {
        /// What to insert.
        text: &'a str,
        /// The host's replacement range, when it gave one.
        replace: Option<Utf16Range>,
    },
    /// Put marked text, an input method's composition, in place of
    /// `replace`, else of the marked text, else of the selection. An empty
    /// `text` deletes the marked text and clears the mark: a cancel.
    ///
    /// `selected` and `clauses` count units of `text` as given. A
    /// single-line buffer turns a CRLF in it into one space, which shifts
    /// the units after it by one; input methods send no line breaks.
    SetMarked {
        /// The composition as it stands.
        text: &'a str,
        /// The selection within it, counted from its start and clamped to
        /// it (an input method may send units past its end).
        selected: Utf16Range,
        /// Its clauses, counted from its start.
        clauses: &'a [MarkedClause],
        /// The host's replacement range, when it gave one.
        replace: Option<Utf16Range>,
    },
    /// Keep the marked text as typed, and clear the mark: a commit.
    Unmark,
    /// Delete the selection, or from the caret to the unit's edge.
    Delete {
        /// Which way.
        dir: EditDirection,
        /// How far.
        unit: EditUnit,
    },
    /// Move the caret, or with `extend` extend the selection as
    /// [`EditBehavior`] says.
    Move {
        /// Which way.
        dir: EditDirection,
        /// How far.
        unit: EditUnit,
        /// Extend the selection (Shift held).
        extend: bool,
    },
    /// Select from `anchor` to `head`, byte offsets snapped to grapheme
    /// boundaries: a click or a drag.
    SetSelection {
        /// Where the selection begins.
        anchor: usize,
        /// Where it ends.
        head: usize,
    },
    /// Select the whole text.
    SelectAll,
    /// Replace the whole text, as a program does, with the selection
    /// clamped to the new text.
    SetText(&'a str),
}

impl Edit<'static> {
    /// The edit a key's command asks for, or `None` for a command this
    /// buffer does not know yet.
    pub const fn from_command(command: TextCommand) -> Option<Self> {
        match command {
            TextCommand::Move { dir, unit, extend } => Some(Self::Move { dir, unit, extend }),
            TextCommand::Delete { dir, unit } => Some(Self::Delete { dir, unit }),
            TextCommand::SelectAll => Some(Self::SelectAll),
            _ => None,
        }
    }
}

/// What an edit changed. Each flag is exact: it is set when, and only
/// when, that part differs after the edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
#[must_use]
pub struct Applied {
    /// The text changed.
    pub text: bool,
    /// The selection changed.
    pub selection: bool,
    /// The marked range or its clauses changed. It compares the range's
    /// bytes, not the text in it: a step that replaces the start of the
    /// marked text with as many bytes, leaving the rest as typed text,
    /// reports `text` and [`Composition::Restarted`] without `marked`.
    pub marked: bool,
    /// Where the edit left a composition, for an undo step that groups it.
    pub composition: Composition,
    /// The text the edit replaced, and with what; `None` when the text did
    /// not change (`text` is false).
    pub change: Option<Change>,
}

/// One splice of an edit, in bytes and in UTF-16 units.
///
/// `removed` bytes at byte `at` of the text before it, `inserted` bytes
/// there now. The span holds the whole splice, not its least difference: a
/// select-all paste over a text that shares its start replaces all of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    /// Where the splice starts, in bytes.
    pub at: u32,
    /// How many bytes it removed.
    pub removed: u32,
    /// How many bytes it inserted.
    pub inserted: u32,
    /// The same in UTF-16 units, for the host's text system.
    pub utf16: Utf16Change,
}

/// A [`Change`] in UTF-16 units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utf16Change {
    /// Where the splice starts.
    pub at: u32,
    /// How many units it removed.
    pub removed: u32,
    /// How many units it inserted.
    pub inserted: u32,
}

/// A composition's edge, as an edit crossed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Composition {
    /// None began or ended.
    #[default]
    None,
    /// Marked text appeared where there was none.
    Started,
    /// The marked text was kept as typed: an insert of text in its place,
    /// an unmark, an edit that unmarked it first, or a cancel elsewhere.
    Committed,
    /// The marked text was deleted: an empty composition step or an
    /// empty insert in its place.
    Cancelled,
    /// The marked text was kept as typed and new marked text began
    /// elsewhere: a commit and a start in one edit.
    Restarted,
}

/// How the shaped text lays the buffer out: what the string alone cannot
/// say. The text engine's shaped run answers for wrapped and mixed-direction
/// text; [`PlainLine`] answers for one left-to-right line.
///
/// The buffer clamps every answer to the text and snaps it onto a grapheme
/// boundary, so a map that answers outside them moves the caret no
/// further than the text's ends.
pub trait CaretMap {
    /// The bytes of the visual line that holds `at`, without the break
    /// that ends it: from the line's logical start to its logical end.
    fn line(&self, text: &str, at: usize) -> Range<usize>;

    /// Whether the screen's left is the text's backward for a character
    /// move at `at`: the direction of the run that holds it, true in
    /// left-to-right text.
    fn left_is_backward(&self, text: &str, at: usize) -> bool;

    /// Whether the screen's left is the text's backward for a move to a
    /// line's, a paragraph's or the text's end at `at`: the direction of
    /// the paragraph, which a run of the other direction inside it does
    /// not change.
    fn line_left_is_backward(&self, text: &str, at: usize) -> bool;
}

/// One left-to-right line, the whole text: the map of a single-line Latin
/// field.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlainLine;

impl CaretMap for PlainLine {
    fn line(&self, text: &str, _at: usize) -> Range<usize> {
        0..text.len()
    }

    fn left_is_backward(&self, _text: &str, _at: usize) -> bool {
        true
    }

    fn line_left_is_backward(&self, _text: &str, _at: usize) -> bool {
        true
    }
}

/// How editing goes where platforms differ. The default is this
/// platform's own ([`EditBehavior::NATIVE`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct EditBehavior {
    /// An extending move to a line's, a paragraph's or the text's end
    /// grows the selection to that end, rather than moving the head alone:
    /// the selection's far end becomes the anchor and the head goes to the
    /// boundary. So Shift-Cmd-Left then Shift-Cmd-Right selects the whole
    /// line. Moves by a character or a word move the head either way.
    ///
    /// The selected range is the Mac's, WebKit's
    /// `EditingBehavior::shouldAlwaysGrowSelectionWhenExtendingToBoundary`,
    /// which WebKit turns on for the Mac only. WebKit keeps the base and
    /// the extent where they were instead of making the boundary the head,
    /// so the next Shift-Arrow can move the other end there.
    pub grow_selection_to_boundary: bool,
    /// An extending move by a word may cross the anchor. When false, as
    /// on the Mac, a word move that would cross it stops on it, so
    /// Option-Shift-Left then Option-Shift-Right from inside a word comes
    /// back to the caret. WebKit's
    /// `EditingBehavior::shouldExtendSelectionByWordOrLineAcrossCaret`,
    /// false for the Mac.
    pub extend_by_word_across_caret: bool,
}

impl EditBehavior {
    /// This platform's behaviour: the selection grows to a boundary on
    /// macOS only.
    pub const NATIVE: Self = Self {
        grow_selection_to_boundary: cfg!(target_os = "macos"),
        extend_by_word_across_caret: !cfg!(target_os = "macos"),
    };

    /// This behaviour with [`Self::grow_selection_to_boundary`] set to
    /// `grow`.
    pub const fn with_grow_selection_to_boundary(self, grow: bool) -> Self {
        Self {
            grow_selection_to_boundary: grow,
            ..self
        }
    }

    /// This behaviour with [`Self::extend_by_word_across_caret`] set to
    /// `across`.
    pub const fn with_extend_by_word_across_caret(self, across: bool) -> Self {
        Self {
            extend_by_word_across_caret: across,
            ..self
        }
    }
}

impl Default for EditBehavior {
    fn default() -> Self {
        Self::NATIVE
    }
}

/// A known position: its byte offset and its UTF-16 offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Mark {
    byte: usize,
    utf16: usize,
}

/// What sees each splice before its bytes move: nothing for a plain
/// [`EditBuffer::apply`], the history for a recording one.
trait Splices {
    /// `range` of `text` is about to become `with`.
    fn splice(&mut self, text: &str, range: Range<usize>, with: &str);
}

impl Splices for () {
    fn splice(&mut self, _: &str, _: Range<usize>, _: &str) {}
}

/// One text field's text, selection and marked text.
#[derive(Debug, Clone, Default)]
pub struct EditBuffer {
    text: String,
    selection: Selection,
    marked: Option<Range<usize>>,
    clauses: Vec<MarkedClause>,
    utf16_len: usize,
    /// Known (byte, UTF-16) pairs, each a valid position at all times:
    /// refreshed to the anchor, the head and the marked ends after each
    /// edit, and kept valid through a splice.
    marks: [Mark; 4],
    single_line: bool,
    behavior: EditBehavior,
}

impl EditBuffer {
    /// An empty buffer, with this platform's behaviour. A single-line one
    /// turns line and paragraph breaks into spaces as they come in.
    pub fn new(single_line: bool) -> Self {
        Self {
            single_line,
            ..Self::default()
        }
    }

    /// An empty buffer whose backing text storage is pre-reserved for at least
    /// `capacity` UTF-8 bytes so steady edits up to `capacity` do not
    /// reallocate.
    #[must_use]
    pub fn with_capacity(capacity: usize, single_line: bool) -> Self {
        Self {
            text: String::with_capacity(capacity),
            single_line,
            ..Self::default()
        }
    }

    /// A buffer holding `text`, with the caret at its end.
    pub fn with_text(text: &str, single_line: bool) -> Self {
        let mut buffer = Self::new(single_line);
        let _ = buffer.apply(Edit::SetText(text), &PlainLine);
        let _ = buffer.apply(
            Edit::Move {
                dir: EditDirection::Forward,
                unit: EditUnit::Document,
                extend: false,
            },
            &PlainLine,
        );
        buffer
    }

    /// The text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The selection.
    pub const fn selection(&self) -> Selection {
        self.selection
    }

    /// The selected text.
    pub fn selected_text(&self) -> &str {
        &self.text[self.selection.range()]
    }

    /// The marked text's bytes, while an input method composes.
    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    /// The marked text's clauses, counted in UTF-16 units from its start.
    pub fn clauses(&self) -> &[MarkedClause] {
        &self.clauses
    }

    /// The text's length in UTF-16 units.
    pub const fn utf16_len(&self) -> usize {
        self.utf16_len
    }

    /// Whether it turns line breaks into spaces.
    pub const fn is_single_line(&self) -> bool {
        self.single_line
    }

    /// How it edits where platforms differ.
    pub const fn behavior(&self) -> EditBehavior {
        self.behavior
    }

    /// Edit the way `behavior` says from now on.
    pub const fn set_behavior(&mut self, behavior: EditBehavior) {
        self.behavior = behavior;
    }

    /// The UTF-16 offset of the byte offset `byte`, clamped to the text
    /// and rounded down to a scalar boundary.
    pub fn utf16_offset(&self, byte: usize) -> usize {
        self.utf16_at(floor_char(&self.text, byte))
    }

    /// The byte offset of the UTF-16 offset `utf16`, clamped to the text;
    /// one inside a surrogate pair rounds down.
    pub fn byte_offset(&self, utf16: usize) -> usize {
        self.byte_at(utf16, false)
    }

    /// `bytes` in UTF-16 units.
    pub fn utf16_range(&self, bytes: Range<usize>) -> Utf16Range {
        let start = self.utf16_offset(bytes.start);
        let end = self.utf16_offset(bytes.end.max(bytes.start));
        Utf16Range::new(to_u32(start), to_u32(end))
    }

    /// A UTF-16 range in bytes: clamped to the text; grown outward to
    /// grapheme boundaries when not empty; snapped back to one boundary
    /// when empty. Reversed ends are taken the right way round.
    pub fn byte_range(&self, range: Utf16Range) -> Range<usize> {
        self.range_in(range, None)
    }

    /// Apply `edit`, with `map` for what the string alone cannot say.
    pub fn apply(&mut self, edit: Edit<'_>, map: &(impl CaretMap + ?Sized)) -> Applied {
        self.apply_to(edit, map, &mut ())
    }

    /// [`Self::apply`], keeping the change in `into`'s history as an
    /// `into.kind` edit, for its undo. The history copies the bytes the
    /// splice removes as it makes it; a composition is kept as one change,
    /// at its end. An edit that changes no text records nothing, and one
    /// that moves only the caret or the selection closes the history's open
    /// group.
    pub fn apply_recorded(
        &mut self,
        edit: Edit<'_>,
        map: &(impl CaretMap + ?Sized),
        into: Recording<'_>,
    ) -> Applied {
        let Recording {
            history,
            kind,
            newest,
        } = into;
        history.recorded(self, edit, map, kind, newest)
    }

    /// [`Self::apply`], telling `sink` of the splice.
    fn apply_to(
        &mut self,
        edit: Edit<'_>,
        map: &(impl CaretMap + ?Sized),
        sink: &mut impl Splices,
    ) -> Applied {
        let before = self.selection;
        let mut applied = match edit {
            Edit::Insert { text, replace } => self.insert(text, replace, sink),
            Edit::SetMarked {
                text,
                selected,
                clauses,
                replace,
            } => self.set_marked(text, selected, clauses, replace, sink),
            Edit::Unmark => self.unmark(),
            Edit::Delete { dir, unit } => self.delete(dir, unit, map, sink),
            Edit::Move { dir, unit, extend } => self.move_by(dir, unit, extend, map),
            Edit::SetSelection { anchor, head } => {
                let applied = self.unmark();
                self.selection = self.snapped(anchor, head);
                applied
            }
            Edit::SelectAll => {
                let applied = self.unmark();
                self.selection = Selection {
                    anchor: 0,
                    head: self.text.len(),
                };
                applied
            }
            Edit::SetText(text) => self.set_text(text, sink),
        };
        applied.selection = self.selection != before;
        self.refresh_marks();
        applied
    }

    fn insert(
        &mut self,
        text: &str,
        replace: Option<Utf16Range>,
        sink: &mut impl Splices,
    ) -> Applied {
        let text = self.normalized(text);
        let target = self.target(replace);
        let old = self.marked.take();
        self.clauses.clear();
        let change = self.splice(target.clone(), &text, sink);
        let caret = snap_forward(&self.text, target.start + text.len());
        self.selection = Selection::caret(caret);
        // Nothing in place of the whole marked text deletes it, as an
        // empty composition step does.
        let composition = match old {
            None => Composition::None,
            Some(old) if text.is_empty() && covers(&target, &old) => Composition::Cancelled,
            Some(_) => Composition::Committed,
        };
        Applied {
            text: change.is_some(),
            marked: composition != Composition::None,
            composition,
            change,
            ..Applied::default()
        }
    }

    fn set_marked(
        &mut self,
        text: &str,
        selected: Utf16Range,
        clauses: &[MarkedClause],
        replace: Option<Utf16Range>,
        sink: &mut impl Splices,
    ) -> Applied {
        let text = self.normalized(text);
        let target = self.target(replace);
        let old = self.marked.take();
        let had = old.is_some();
        // Whether the edit replaces the whole old composition, or leaves
        // some of it behind as committed text.
        let covered = old.as_ref().is_some_and(|old| covers(&target, old));
        let change = self.splice(target.clone(), &text, sink);
        let start = target.start;
        let units = utf16_len(&text);
        let clamp = |clause: &MarkedClause| MarkedClause {
            range: Utf16Range::new(
                clause.range.start.min(to_u32(units)),
                clause.range.end.min(to_u32(units)),
            ),
            selected: clause.selected,
        };
        let clauses_changed = if text.is_empty() {
            !self.clauses.is_empty()
        } else {
            self.clauses.len() != clauses.len()
                || self
                    .clauses
                    .iter()
                    .zip(clauses)
                    .any(|(&a, b)| a != clamp(b))
        };
        self.clauses.clear();
        let composition = if text.is_empty() {
            self.selection = Selection::caret(snap_forward(&self.text, start));
            match (had, covered) {
                (false, _) => Composition::None,
                (true, true) => Composition::Cancelled,
                (true, false) => Composition::Committed,
            }
        } else {
            self.marked = Some(start..start + text.len());
            self.clauses.extend(clauses.iter().map(clamp));
            let selected = Utf16Range::new(selected.start, selected.end);
            let at = |unit: u32, up: bool| start + byte_in(&text, unit as usize, up);
            self.selection = Selection {
                anchor: at(selected.start, false),
                head: at(selected.end, !selected.is_empty()),
            };
            match (had, covered) {
                (false, _) => Composition::Started,
                (true, true) => Composition::None,
                (true, false) => Composition::Restarted,
            }
        };
        Applied {
            text: change.is_some(),
            marked: self.marked != old || clauses_changed,
            composition,
            change,
            ..Applied::default()
        }
    }

    /// Clear the mark, keeping the text; snap the selection back onto
    /// grapheme boundaries.
    fn unmark(&mut self) -> Applied {
        if self.marked.take().is_none() {
            return Applied::default();
        }
        self.clauses.clear();
        self.selection = self.snapped(self.selection.anchor, self.selection.head);
        Applied {
            marked: true,
            composition: Composition::Committed,
            ..Applied::default()
        }
    }

    fn delete(
        &mut self,
        dir: EditDirection,
        unit: EditUnit,
        map: &(impl CaretMap + ?Sized),
        sink: &mut impl Splices,
    ) -> Applied {
        let mut applied = self.unmark();
        let range = if self.selection.is_caret() {
            let at = self.selection.head;
            let backward = self.backward(at, dir, unit, map);
            let to = self.edge(at, backward, unit, map);
            at.min(to)..at.max(to)
        } else {
            self.selection.range()
        };
        if range.is_empty() {
            return applied;
        }
        applied.change = self.splice(range.clone(), "", sink);
        applied.text = applied.change.is_some();
        self.selection = Selection::caret(snap_forward(&self.text, range.start));
        applied
    }

    fn move_by(
        &mut self,
        dir: EditDirection,
        unit: EditUnit,
        extend: bool,
        map: &(impl CaretMap + ?Sized),
    ) -> Applied {
        let applied = self.unmark();
        let selection = self.selection;
        let range = selection.range();
        // The direction is read once, at the head, and kept: a selection
        // that crosses into a run of the other direction does not turn the
        // move around at its far end.
        let backward = self.backward(selection.head, dir, unit, map);
        if extend && is_boundary(unit) && self.behavior.grow_selection_to_boundary {
            let (anchor, from) = if backward {
                (range.end, range.start)
            } else {
                (range.start, range.end)
            };
            self.selection = Selection {
                anchor,
                head: self.edge(from, backward, unit, map),
            };
            return applied;
        }
        if extend {
            let head = self.edge(selection.head, backward, unit, map);
            let anchor = selection.anchor;
            let crosses = (selection.head < anchor && anchor < head)
                || (head < anchor && anchor < selection.head);
            self.selection.head = if crosses
                && unit == EditUnit::Word
                && !self.behavior.extend_by_word_across_caret
            {
                anchor
            } else {
                head
            };
            return applied;
        }
        let from = match (selection.is_caret(), backward) {
            (true, _) => selection.head,
            (false, true) => range.start,
            (false, false) => range.end,
        };
        // A plain arrow with a selection goes to its edge, as on macOS.
        let to = if !selection.is_caret() && unit == EditUnit::Grapheme {
            from
        } else {
            self.edge(from, backward, unit, map)
        };
        self.selection = Selection::caret(to);
        applied
    }

    fn set_text(&mut self, text: &str, sink: &mut impl Splices) -> Applied {
        let mut applied = self.unmark();
        let text = self.normalized(text);
        applied.change = self.splice(0..self.text.len(), &text, sink);
        applied.text = applied.change.is_some();
        self.selection = self.snapped(self.selection.anchor, self.selection.head);
        applied
    }

    /// Where an edit with no range of its own goes: the host's replacement
    /// range, else the marked text, else the selection.
    fn target(&self, replace: Option<Utf16Range>) -> Range<usize> {
        match (replace, &self.marked) {
            (Some(range), marked) => self.range_in(range, marked.clone()),
            (None, Some(marked)) => marked.clone(),
            (None, None) => self.selection.range(),
        }
    }

    /// `range` in bytes, clamped to the text: an end inside `marked` (its
    /// ends included) rounds to a scalar; any other grows outward to a
    /// grapheme boundary, but never across the mark, so a host's range
    /// next to marked text never takes it (an empty range snaps back and
    /// stays empty).
    fn range_in(&self, range: Utf16Range, marked: Option<Range<usize>>) -> Range<usize> {
        let range = Utf16Range::new(range.start, range.end);
        let inside = |at: usize| {
            marked
                .as_ref()
                .is_some_and(|m| m.start <= at && at <= m.end)
        };
        let start = self.byte_at(range.start as usize, false);
        let start = match &marked {
            _ if inside(start) => start,
            Some(m) if m.end < start => snap_back(&self.text, start).max(m.end),
            _ => snap_back(&self.text, start),
        };
        if range.is_empty() {
            return start..start;
        }
        let end = self.byte_at(range.end as usize, true);
        let end = match &marked {
            _ if inside(end) => end,
            Some(m) if end < m.start => snap_forward(&self.text, end).min(m.start),
            _ => snap_forward(&self.text, end),
        };
        start..end.max(start)
    }

    /// Whether `dir` goes toward the text's start at `at`, for a move by
    /// `unit`.
    fn backward(
        &self,
        at: usize,
        dir: EditDirection,
        unit: EditUnit,
        map: &(impl CaretMap + ?Sized),
    ) -> bool {
        let left_is_backward = || {
            if is_boundary(unit) {
                map.line_left_is_backward(&self.text, at)
            } else {
                map.left_is_backward(&self.text, at)
            }
        };
        match dir {
            EditDirection::Backward => true,
            EditDirection::Forward => false,
            EditDirection::Left => left_is_backward(),
            EditDirection::Right => !left_is_backward(),
        }
    }

    /// The edge one `unit` from `at`, toward the text's start when
    /// `backward`, on a grapheme boundary.
    fn edge(
        &self,
        at: usize,
        backward: bool,
        unit: EditUnit,
        map: &(impl CaretMap + ?Sized),
    ) -> usize {
        let text = self.text.as_str();
        match (unit, backward) {
            (EditUnit::Grapheme, true) => prev_grapheme(text, at).unwrap_or(at),
            (EditUnit::Grapheme, false) => next_grapheme(text, at).unwrap_or(at),
            // A word bound can fall inside a grapheme (a spacing mark, a
            // prepended mark), so it is snapped outward.
            (EditUnit::Word, true) => snap_back(text, word_start_before(text, at)),
            (EditUnit::Word, false) => snap_forward(text, word_end_after(text, at)),
            // A map's line that does not hold `at` (a stale shape) moves
            // the caret no further than `at` the wrong way.
            (EditUnit::Line, true) => {
                let line = map.line(text, at);
                snap_back(text, line.start.min(line.end).min(at))
            }
            (EditUnit::Line, false) => {
                let line = map.line(text, at);
                snap_forward(text, line.start.max(line.end).max(at))
            }
            (EditUnit::Paragraph, true) => paragraph(text, at).start,
            (EditUnit::Paragraph, false) => paragraph(text, at).end,
            (EditUnit::Document, true) => 0,
            (EditUnit::Document, false) => text.len(),
        }
    }

    /// `anchor` and `head` clamped to the text and on grapheme boundaries:
    /// a caret snaps back, a range grows outward.
    fn snapped(&self, anchor: usize, head: usize) -> Selection {
        let text = self.text.as_str();
        if anchor == head {
            return Selection::caret(snap_back(text, anchor));
        }
        let (start, end) = (anchor.min(head), anchor.max(head));
        let (start, end) = (snap_back(text, start), snap_forward(text, end));
        if anchor < head {
            Selection {
                anchor: start,
                head: end,
            }
        } else {
            Selection {
                anchor: end,
                head: start,
            }
        }
    }

    /// `text` as this buffer takes it: a single line's breaks as spaces
    /// (CR LF as one). One pass into one allocation: a space is never
    /// longer than the break it stands for, so the copy never outgrows
    /// `text`'s length.
    fn normalized<'t>(&self, text: &'t str) -> Cow<'t, str> {
        if !self.single_line || !text.contains(is_break) {
            return Cow::Borrowed(text);
        }
        let mut folded = String::with_capacity(text.len());
        let mut rest = text;
        while let Some((at, c)) = rest.char_indices().find(|&(_, c)| is_break(c)) {
            folded.push_str(&rest[..at]);
            folded.push(' ');
            let after = &rest[at + c.len_utf8()..];
            rest = if c == '\r' {
                after.strip_prefix('\n').unwrap_or(after)
            } else {
                after
            };
        }
        folded.push_str(rest);
        Cow::Owned(folded)
    }

    /// Replace `range` with `with`, keeping the UTF-16 length and the
    /// bookmarks right, and telling `sink` first. The change, when the
    /// text changed.
    fn splice(
        &mut self,
        range: Range<usize>,
        with: &str,
        sink: &mut impl Splices,
    ) -> Option<Change> {
        if range.is_empty() && with.is_empty() {
            return None;
        }
        sink.splice(&self.text, range.clone(), with);
        let start = Mark {
            byte: range.start,
            utf16: self.utf16_at(range.start),
        };
        let removed = utf16_len(&self.text[range.clone()]);
        let added = utf16_len(with);
        let changed = self.text[range.clone()] != *with;
        let change = changed.then(|| Change {
            at: to_u32(range.start),
            removed: to_u32(range.len()),
            inserted: to_u32(with.len()),
            utf16: Utf16Change {
                at: to_u32(start.utf16),
                removed: to_u32(removed),
                inserted: to_u32(added),
            },
        });
        self.text.replace_range(range.clone(), with);
        self.utf16_len = self.utf16_len - removed + added;
        for mark in &mut self.marks {
            if mark.byte >= range.end {
                mark.byte = mark.byte - range.len() + with.len();
                mark.utf16 = mark.utf16 - removed + added;
            } else if mark.byte > range.start {
                *mark = start;
            }
        }
        change
    }

    /// Re-aim the bookmarks at the anchor, the head and the marked ends.
    fn refresh_marks(&mut self) {
        let (start, end) = self
            .marked
            .clone()
            .map_or((self.selection.anchor, self.selection.head), |marked| {
                (marked.start, marked.end)
            });
        let fresh = [self.selection.anchor, self.selection.head, start, end].map(|byte| Mark {
            byte,
            utf16: self.utf16_at(byte),
        });
        self.marks = fresh;
    }

    /// The nearest known position to `byte`: a bookmark, the start or the
    /// end.
    fn nearest(&self, key: impl Fn(Mark) -> usize, to: usize) -> Mark {
        let end = Mark {
            byte: self.text.len(),
            utf16: self.utf16_len,
        };
        self.marks
            .iter()
            .copied()
            .chain([Mark::default(), end])
            .min_by_key(|&mark| key(mark).abs_diff(to))
            .unwrap_or_default()
    }

    /// The UTF-16 offset of `byte`, a scalar boundary, walked from the
    /// nearest known position.
    fn utf16_at(&self, byte: usize) -> usize {
        let from = self.nearest(|mark| mark.byte, byte);
        if byte >= from.byte {
            from.utf16 + utf16_len(&self.text[from.byte..byte])
        } else {
            from.utf16 - utf16_len(&self.text[byte..from.byte])
        }
    }

    /// The byte offset of the UTF-16 offset `utf16`, clamped to the text.
    /// One inside a surrogate pair rounds up when `up`, else down.
    fn byte_at(&self, utf16: usize, up: bool) -> usize {
        let utf16 = utf16.min(self.utf16_len);
        let from = self.nearest(|mark| mark.utf16, utf16);
        let (mut byte, mut units) = (from.byte, from.utf16);
        if utf16 >= units {
            for c in self.text[byte..].chars() {
                if units >= utf16 {
                    break;
                }
                if units + c.len_utf16() > utf16 && !up {
                    break;
                }
                units += c.len_utf16();
                byte += c.len_utf8();
            }
        } else {
            for c in self.text[..byte].chars().rev() {
                if units <= utf16 {
                    break;
                }
                if units - c.len_utf16() < utf16 && up {
                    break;
                }
                units -= c.len_utf16();
                byte -= c.len_utf8();
            }
        }
        byte
    }
}

/// A paragraph's end: CR, LF, or a bidi paragraph separator the text
/// engine also ends a paragraph at (U+001C..=U+001E, NEL U+0085 and
/// U+2029). What [`EditUnit::Paragraph`] stops at.
const fn is_paragraph_break(c: char) -> bool {
    matches!(c, '\n' | '\r') || is_unsplit_paragraph_separator(c)
}

/// A paragraph's end or another mandatory line break (U+000B, U+000C,
/// U+2028): what a single-line buffer turns into a space.
const fn is_break(c: char) -> bool {
    is_paragraph_break(c) || matches!(c, '\u{B}' | '\u{C}' | '\u{2028}')
}

/// Whether `outer` holds all of `inner`.
const fn covers(outer: &Range<usize>, inner: &Range<usize>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

/// Whether a move by `unit` goes to a line's, a paragraph's or the
/// text's edge, so takes the paragraph's direction and, extending, may
/// grow the selection.
const fn is_boundary(unit: EditUnit) -> bool {
    matches!(
        unit,
        EditUnit::Line | EditUnit::Paragraph | EditUnit::Document
    )
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

fn to_u32(units: usize) -> u32 {
    u32::try_from(units).unwrap_or(u32::MAX)
}

/// The byte offset of `units` UTF-16 units into `text`, clamped to it; one
/// inside a surrogate pair rounds up when `up`, else down.
fn byte_in(text: &str, units: usize, up: bool) -> usize {
    let mut seen = 0;
    for (byte, c) in text.char_indices() {
        if seen >= units {
            return byte;
        }
        if seen + c.len_utf16() > units && !up {
            return byte;
        }
        seen += c.len_utf16();
    }
    text.len()
}

/// `at` clamped to `text` and rounded down to a scalar boundary.
fn floor_char(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// `at` clamped to `text` and rounded up to a scalar boundary.
fn ceil_char(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

/// Where each of `text`'s extended grapheme clusters starts, as a byte
/// offset, in order.
///
/// These are the boundaries an [`EditBuffer`]'s selection sits on outside
/// marked text, all but `text.len()`. A letter and its combining accents, a flag and an emoji
/// sequence are one cluster each. One pass with no shaping and no
/// allocation: a password field draws one bullet per cluster from it.
pub fn grapheme_starts(text: &str) -> impl Iterator<Item = usize> + '_ {
    text.grapheme_indices(true).map(|(at, _)| at)
}

fn is_grapheme_boundary(text: &str, at: usize) -> bool {
    GraphemeCursor::new(at, text.len(), true)
        .is_boundary(text, 0)
        .unwrap_or(true)
}

fn prev_grapheme(text: &str, at: usize) -> Option<usize> {
    GraphemeCursor::new(at, text.len(), true)
        .prev_boundary(text, 0)
        .ok()
        .flatten()
}

fn next_grapheme(text: &str, at: usize) -> Option<usize> {
    GraphemeCursor::new(at, text.len(), true)
        .next_boundary(text, 0)
        .ok()
        .flatten()
}

/// `at` clamped to `text` and moved back onto a grapheme boundary.
fn snap_back(text: &str, at: usize) -> usize {
    let at = floor_char(text, at);
    if is_grapheme_boundary(text, at) {
        at
    } else {
        prev_grapheme(text, at).unwrap_or(0)
    }
}

/// `at` clamped to `text` and moved forward onto a grapheme boundary.
fn snap_forward(text: &str, at: usize) -> usize {
    let at = ceil_char(text, at);
    if is_grapheme_boundary(text, at) {
        at
    } else {
        next_grapheme(text, at).unwrap_or(text.len())
    }
}

/// The paragraph that holds `at`, without its break.
fn paragraph(text: &str, at: usize) -> Range<usize> {
    paragraph_start(text, at)..paragraph_end(text, at)
}

/// The start of the paragraph that holds `at`: just after the break before
/// it, read back from `at` only.
fn paragraph_start(text: &str, at: usize) -> usize {
    text[..at].rfind(is_paragraph_break).map_or(0, |index| {
        index + text[index..].chars().next().map_or(1, char::len_utf8)
    })
}

/// The end of the paragraph that holds `at`: its break, or the text's end,
/// read on from `at` only.
fn paragraph_end(text: &str, at: usize) -> usize {
    text[at..]
        .find(is_paragraph_break)
        .map_or(text.len(), |index| at + index)
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[test]
    fn with_capacity_reserves_without_changing_empty_state() {
        let buf = EditBuffer::with_capacity(256, true);
        assert!(buf.text().is_empty());
        assert!(buf.is_single_line());
        assert_eq!(buf.selection(), Selection::caret(0));
        assert!(buf.text.capacity() >= 256);
    }
}
