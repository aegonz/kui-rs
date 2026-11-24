//! Text editing's plain vocabulary.
//!
//! A key's editing command ([`TextCommand`]) and the ranges that the
//! host's text system speaks in ([`Utf16Range`], [`MarkedClause`]). The
//! core's key event carries the command, kui-text's edit buffer applies it,
//! and the host's text-input client sends it. That is why the types live
//! here, where all three can name them.

/// Which way a move or a delete goes.
///
/// `Backward` and `Forward` follow the text's order. `Left` and `Right`
/// follow the screen: in right-to-left text, `Left` goes forward. AppKit's
/// selectors name both kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditDirection {
    /// Toward the text's start.
    Backward,
    /// Toward the text's end.
    Forward,
    /// Toward the screen's left.
    Left,
    /// Toward the screen's right.
    Right,
}

/// How far a move or a delete goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditUnit {
    /// One user-perceived character: an extended grapheme cluster.
    Grapheme,
    /// To the next word's edge, skipping spaces and punctuation on the
    /// way, as Option-Arrow does on macOS.
    Word,
    /// To the line's edge: its start going backward, its end going
    /// forward.
    Line,
    /// To the paragraph's edge.
    Paragraph,
    /// To the text's edge.
    Document,
}

/// What an editing key asks of a text field.
///
/// A move with `extend` (Shift held) extends the selection: it moves the
/// head and keeps the anchor, except where the edit buffer's behaviour
/// says otherwise (on the Mac a move to a line's, a paragraph's or the
/// text's edge grows the selection there, and a word move stops at the
/// anchor rather than crossing it). A delete removes the selection if
/// there is one, else the text from the caret to the unit's edge. New
/// commands may be added, so a match outside this crate needs a wildcard
/// arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TextCommand {
    /// Move the caret, or the selection's head.
    Move {
        /// Which way.
        dir: EditDirection,
        /// How far.
        unit: EditUnit,
        /// Extend the selection rather than move a caret.
        extend: bool,
    },
    /// Delete the selection, or from the caret to the unit's edge.
    Delete {
        /// Which way.
        dir: EditDirection,
        /// How far.
        unit: EditUnit,
    },
    /// Select the whole text.
    SelectAll,
}

/// A range of UTF-16 code units, the unit AppKit's text system counts in.
///
/// `start` is at or before `end`: [`Utf16Range::new`] swaps them when they
/// come the other way round. A range built by its fields the wrong way
/// round has no length; kui-text's edit buffer takes its ends the right
/// way round.
/// AppKit's "not found" is not a range: a field that may have none takes
/// an `Option<Utf16Range>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Utf16Range {
    /// The first unit.
    pub start: u32,
    /// One past the last unit.
    pub end: u32,
}

impl Utf16Range {
    /// The range from `start` to `end`, swapped when they come the other
    /// way round.
    pub const fn new(start: u32, end: u32) -> Self {
        if start <= end {
            Self { start, end }
        } else {
            Self {
                start: end,
                end: start,
            }
        }
    }

    /// The empty range at `at`.
    pub const fn empty(at: u32) -> Self {
        Self { start: at, end: at }
    }

    /// How many units it covers.
    pub const fn len(self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    /// Whether it covers none.
    pub const fn is_empty(self) -> bool {
        self.end <= self.start
    }
}

/// One clause of marked text: its range within the marked string, and
/// whether it is the clause the input method has selected, which is
/// underlined thick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MarkedClause {
    /// Its units, counted from the marked string's start.
    pub range: Utf16Range,
    /// The input method's selected clause.
    pub selected: bool,
}

#[cfg(test)]
mod tests {
    use super::Utf16Range;

    /// A range taken either way round is the same; one built the wrong way
    /// round by its fields is empty, never a huge length.
    #[test]
    fn a_range_keeps_its_ends_in_order() {
        assert_eq!(Utf16Range::new(5, 2), Utf16Range::new(2, 5));
        assert_eq!(Utf16Range::new(5, 2).len(), 3);
        assert!(Utf16Range::empty(4).is_empty());
        let reversed = Utf16Range { start: 5, end: 2 };
        assert_eq!((reversed.len(), reversed.is_empty()), (0, true));
    }
}
