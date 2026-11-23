//! The edit buffer: one text field's text, selection and marked text, and
//! the edits that change them.
//!
//! This is the one editing model that the Latin-only field (W3a) uses now
//! and that IME (T2) drives later; the design is the IME note's §2
//! (F-213). The buffer is headless. It applies [`Edit`]s and nothing
//! else. A key's [`TextCommand`] becomes an edit through
//! [`Edit::from_command`]; T2 adds the input method's edits, and the buffer
//! does not change for them.
//!
//! **Positions.** The text is UTF-8, and every position is a byte offset.
//! - The selection (an anchor and a head) sits on extended grapheme
//!   boundaries, re-snapped after every edit, because an inserted
//!   combining mark or joiner can join a neighbour.
//! - Marked text and a selection inside it sit on scalar-value boundaries
//!   instead. Otherwise a combining mark marked after a committed base
//!   letter would pull the letter into the mark, and a cancel would delete
//!   it.
//! - AppKit counts in UTF-16 units ([`Utf16Range`]). The buffer keeps the
//!   text's UTF-16 length and a few (byte, unit) bookmarks, at the anchor,
//!   the head and the marked ends, so a conversion walks from the nearest
//!   bookmark, never the whole text.
//!
//! **What the string alone cannot say** comes from a [`CaretMap`]: which
//! way the screen's left goes, and where a wrapped line starts and ends.
//! The text engine's shaped run will answer those. For one left-to-right
//! line, [`PlainLine`] does.

use std::borrow::Cow;
use std::ops::Range;

use kui_types::{EditDirection, EditUnit, MarkedClause, TextCommand, Utf16Range};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

#[cfg(test)]
mod tests;

/// The selection: an anchor, where it began, and a head, where it ends and
/// the caret is. Both are byte offsets; when they are equal, it is a caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Selection {
    /// Where the selection began. A Shift move keeps it.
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
/// insertion never becomes a deletion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Edit<'a> {
    /// Insert `text` in place of `replace`, else of the marked text, else
    /// of the selection, and leave the caret after it. It always clears
    /// the mark: committing marked text is an insert in its place.
    Insert {
        /// What to insert.
        text: &'a str,
        /// AppKit's replacement range, when it gave one.
        replace: Option<Utf16Range>,
    },
    /// Put marked text, an input method's composition, in place of
    /// `replace`, else of the marked text, else of the selection. An empty
    /// `text` deletes the marked text and clears the mark: a cancel.
    SetMarked {
        /// The composition as it stands.
        text: &'a str,
        /// The selection within it, counted from its start and clamped to
        /// it (an input method may send units past its end).
        selected: Utf16Range,
        /// Its clauses, counted from its start.
        clauses: &'a [MarkedClause],
        /// AppKit's replacement range, when it gave one.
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
    /// Move the caret, or with `extend` the selection's head.
    Move {
        /// Which way.
        dir: EditDirection,
        /// How far.
        unit: EditUnit,
        /// Keep the anchor (Shift held).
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

/// What an edit changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[must_use]
pub struct Applied {
    /// The text changed.
    pub text: bool,
    /// The selection changed.
    pub selection: bool,
    /// The marked range or its clauses changed.
    pub marked: bool,
    /// Where the edit left a composition, for an undo step that groups it.
    pub composition: Composition,
}

/// A composition's edge, as an edit crossed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Composition {
    /// None began or ended.
    #[default]
    None,
    /// Marked text appeared where there was none.
    Started,
    /// The marked text was kept as typed: an insert in its place, an
    /// unmark, or another edit that unmarked it first.
    Committed,
    /// The marked text was deleted.
    Cancelled,
}

/// How the shaped text lays the buffer out: what the string alone cannot
/// say. The text engine's shaped run answers for wrapped and mixed-direction
/// text; [`PlainLine`] answers for one left-to-right line.
pub trait CaretMap {
    /// The bytes of the visual line that holds `at`.
    fn line(&self, text: &str, at: usize) -> Range<usize>;

    /// Whether the screen's left is the text's backward at `at`: true in
    /// left-to-right text.
    fn left_is_backward(&self, text: &str, at: usize) -> bool;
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
}

/// A known position: its byte offset and its UTF-16 offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Mark {
    byte: usize,
    utf16: usize,
}

/// One text field's text, selection and marked text (the IME note §2).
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
}

impl EditBuffer {
    /// An empty buffer. A single-line one turns line and paragraph breaks
    /// into spaces as they come in.
    pub fn new(single_line: bool) -> Self {
        Self {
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
    /// when empty.
    pub fn byte_range(&self, range: Utf16Range) -> Range<usize> {
        if range.is_empty() {
            let at = snap_back(&self.text, self.byte_at(range.start as usize, false));
            return at..at;
        }
        let start = snap_back(&self.text, self.byte_at(range.start as usize, false));
        let end = snap_forward(&self.text, self.byte_at(range.end as usize, true));
        start..end.max(start)
    }

    /// Apply `edit`, with `map` for what the string alone cannot say.
    pub fn apply(&mut self, edit: Edit<'_>, map: &impl CaretMap) -> Applied {
        let before = self.selection;
        let mut applied = match edit {
            Edit::Insert { text, replace } => self.insert(text, replace),
            Edit::SetMarked {
                text,
                selected,
                clauses,
                replace,
            } => self.set_marked(text, selected, clauses, replace),
            Edit::Unmark => self.unmark(),
            Edit::Delete { dir, unit } => self.delete(dir, unit, map),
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
            Edit::SetText(text) => self.set_text(text),
        };
        applied.selection |= self.selection != before;
        self.refresh_marks();
        applied
    }

    fn insert(&mut self, text: &str, replace: Option<Utf16Range>) -> Applied {
        let text = self.normalized(text);
        let target = self.target(replace);
        let committed = self.marked.take().is_some();
        self.clauses.clear();
        let changed = self.splice(target.clone(), &text);
        let caret = snap_forward(&self.text, target.start + text.len());
        self.selection = Selection::caret(caret);
        Applied {
            text: changed,
            marked: committed,
            composition: if committed {
                Composition::Committed
            } else {
                Composition::None
            },
            ..Applied::default()
        }
    }

    fn set_marked(
        &mut self,
        text: &str,
        selected: Utf16Range,
        clauses: &[MarkedClause],
        replace: Option<Utf16Range>,
    ) -> Applied {
        let text = self.normalized(text);
        let target = self.target(replace);
        let had = self.marked.take().is_some();
        let changed = self.splice(target.clone(), &text);
        self.clauses.clear();
        let start = target.start;
        let composition = if text.is_empty() {
            self.selection = Selection::caret(snap_forward(&self.text, start));
            if had {
                Composition::Cancelled
            } else {
                Composition::None
            }
        } else {
            let units = utf16_len(&text);
            self.marked = Some(start..start + text.len());
            self.clauses
                .extend(clauses.iter().map(|clause| MarkedClause {
                    range: Utf16Range::new(
                        clause.range.start.min(to_u32(units)),
                        clause.range.end.min(to_u32(units)),
                    ),
                    selected: clause.selected,
                }));
            let at = |unit: u32| start + byte_in(&text, (unit as usize).min(units));
            self.selection = Selection {
                anchor: at(selected.start),
                head: at(selected.end),
            };
            if had {
                Composition::None
            } else {
                Composition::Started
            }
        };
        Applied {
            text: changed,
            marked: had || self.marked.is_some(),
            composition,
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

    fn delete(&mut self, dir: EditDirection, unit: EditUnit, map: &impl CaretMap) -> Applied {
        let mut applied = self.unmark();
        let range = if self.selection.is_caret() {
            let at = self.selection.head;
            let to = self.edge(at, dir, unit, map);
            at.min(to)..at.max(to)
        } else {
            self.selection.range()
        };
        if range.is_empty() {
            return applied;
        }
        applied.text = self.splice(range.clone(), "");
        self.selection = Selection::caret(snap_forward(&self.text, range.start));
        applied
    }

    fn move_by(
        &mut self,
        dir: EditDirection,
        unit: EditUnit,
        extend: bool,
        map: &impl CaretMap,
    ) -> Applied {
        let applied = self.unmark();
        let selection = self.selection;
        if extend {
            self.selection.head = self.edge(selection.head, dir, unit, map);
            return applied;
        }
        let backward = self.backward(selection.head, dir, map);
        let range = selection.range();
        let from = match (selection.is_caret(), backward) {
            (true, _) => selection.head,
            (false, true) => range.start,
            (false, false) => range.end,
        };
        // A plain arrow with a selection goes to its edge, as on macOS.
        let to = if !selection.is_caret() && unit == EditUnit::Grapheme {
            from
        } else {
            self.edge(from, dir, unit, map)
        };
        self.selection = Selection::caret(to);
        applied
    }

    fn set_text(&mut self, text: &str) -> Applied {
        let mut applied = self.unmark();
        let text = self.normalized(text);
        applied.text = self.splice(0..self.text.len(), &text);
        self.selection = self.snapped(self.selection.anchor, self.selection.head);
        applied
    }

    /// Where an edit with no range of its own goes: AppKit's replacement
    /// range, else the marked text, else the selection.
    fn target(&self, replace: Option<Utf16Range>) -> Range<usize> {
        match (replace, &self.marked) {
            (Some(range), _) => self.byte_range(range),
            (None, Some(marked)) => marked.clone(),
            (None, None) => self.selection.range(),
        }
    }

    /// Whether `dir` goes toward the text's start at `at`.
    fn backward(&self, at: usize, dir: EditDirection, map: &impl CaretMap) -> bool {
        match dir {
            EditDirection::Backward => true,
            EditDirection::Forward => false,
            EditDirection::Left => map.left_is_backward(&self.text, at),
            EditDirection::Right => !map.left_is_backward(&self.text, at),
        }
    }

    /// The edge one `unit` from `at` toward `dir`.
    fn edge(&self, at: usize, dir: EditDirection, unit: EditUnit, map: &impl CaretMap) -> usize {
        let text = self.text.as_str();
        let backward = self.backward(at, dir, map);
        match (unit, backward) {
            (EditUnit::Grapheme, true) => prev_grapheme(text, at).unwrap_or(at),
            (EditUnit::Grapheme, false) => next_grapheme(text, at).unwrap_or(at),
            (EditUnit::Word, true) => word_start_before(text, at),
            (EditUnit::Word, false) => word_end_after(text, at),
            (EditUnit::Line, true) => map.line(text, at).start,
            (EditUnit::Line, false) => map.line(text, at).end,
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

    /// `text` as this buffer takes it: a single line's breaks as spaces.
    fn normalized<'t>(&self, text: &'t str) -> Cow<'t, str> {
        if !self.single_line || !text.contains(is_break) {
            return Cow::Borrowed(text);
        }
        Cow::Owned(text.replace("\r\n", " ").replace(is_break, " "))
    }

    /// Replace `range` with `with`, keeping the UTF-16 length and the
    /// bookmarks right. Whether the text changed.
    fn splice(&mut self, range: Range<usize>, with: &str) -> bool {
        if range.is_empty() && with.is_empty() {
            return false;
        }
        let start = Mark {
            byte: range.start,
            utf16: self.utf16_at(range.start),
        };
        let removed = utf16_len(&self.text[range.clone()]);
        let added = utf16_len(with);
        let changed = self.text[range.clone()] != *with;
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
        changed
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

/// A line or paragraph break: what a single-line buffer turns into a
/// space.
const fn is_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// A paragraph's end: what [`EditUnit::Paragraph`] stops at.
const fn is_paragraph_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2029}')
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

fn to_u32(units: usize) -> u32 {
    u32::try_from(units).unwrap_or(u32::MAX)
}

/// The byte offset of `units` UTF-16 units into `text`; one inside a
/// surrogate pair rounds down.
fn byte_in(text: &str, units: usize) -> usize {
    let mut seen = 0;
    for (byte, c) in text.char_indices() {
        if seen + c.len_utf16() > units {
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

/// `at` moved back onto a grapheme boundary.
fn snap_back(text: &str, at: usize) -> usize {
    let at = floor_char(text, at);
    if is_grapheme_boundary(text, at) {
        at
    } else {
        prev_grapheme(text, at).unwrap_or(0)
    }
}

/// `at` moved forward onto a grapheme boundary.
fn snap_forward(text: &str, at: usize) -> usize {
    let at = floor_char(text, at);
    if is_grapheme_boundary(text, at) {
        at
    } else {
        next_grapheme(text, at).unwrap_or(text.len())
    }
}

/// A word, for a word move: a segment with a letter or a digit. Spaces and
/// punctuation are skipped on the way, as Option-Arrow does on macOS;
/// UAX #29's bounds alone would stop at each.
fn is_word(segment: &str) -> bool {
    segment.chars().any(char::is_alphanumeric)
}

/// The start of the word before `at`, or of the word `at` is inside.
fn word_start_before(text: &str, at: usize) -> usize {
    let mut start = 0;
    for (index, segment) in text.split_word_bound_indices() {
        if index >= at {
            break;
        }
        if is_word(segment) {
            start = index;
        }
    }
    start
}

/// The end of the word after `at`, or of the word `at` is inside.
fn word_end_after(text: &str, at: usize) -> usize {
    text.split_word_bound_indices()
        .map(|(index, segment)| (index + segment.len(), segment))
        .find(|&(end, segment)| end > at && is_word(segment))
        .map_or(text.len(), |(end, _)| end)
}

/// The paragraph that holds `at`, without its break.
fn paragraph(text: &str, at: usize) -> Range<usize> {
    let start = text[..at].rfind(is_paragraph_break).map_or(0, |index| {
        index + text[index..].chars().next().map_or(1, char::len_utf8)
    });
    let end = text[at..]
        .find(is_paragraph_break)
        .map_or(text.len(), |index| at + index);
    start..end
}
