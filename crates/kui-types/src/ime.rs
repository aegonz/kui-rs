//! What the host's text client answers the OS from: the focused text
//! field's state as the UI thread last published it.
//!
//! The UI thread asks the focused text node for an [`ImeSnapshotLocal`],
//! moves it into window coordinates and publishes it as an
//! [`ImeSnapshot`], with the sequence fields that tell the main thread
//! which of its own text inputs the snapshot already includes. Both are
//! plain `Copy` values of fixed size, so a publish copies about half a
//! kilobyte and allocates nothing.
//!
//! Both threads predict a field's answer from its last one and the text
//! inputs sent since, by the same rules ([`ImePrediction`]), and decide
//! which inputs a composition's end drops by the same test
//! ([`TextEntry::ended_by`]), so they agree on every input's fate.

use crate::{Rect, Utf16Range};

/// A text node's answer about itself, in its own coordinates.
///
/// Its length, selection and marked text are in UTF-16 units (AppKit's);
/// the rects place the input method's windows; a window of its text comes
/// with the x of each boundary in it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImeSnapshotLocal {
    /// The text's length.
    pub utf16_len: u32,
    /// The selection; empty at the caret.
    pub selected: Utf16Range,
    /// The marked text (a composition), if any.
    pub marked: Option<Utf16Range>,
    /// The field's edit count, wrapping: one more for each insert and each
    /// mark from the host's text system that it applies, even one that
    /// leaves the text as it was, and at least one more for each other
    /// change to its text: a program's, a command's, or one it made to an
    /// insert or a mark it was sent. An unmark changes no text. The core
    /// predicts it from the host's inputs, so a change the host did not
    /// send shows even when it keeps the length, the selection and the
    /// marked range ("AAPL" set to "MSFT").
    pub revision: u32,
    /// The caret.
    pub caret: Rect,
    /// The selection's start.
    pub selection_start: Rect,
    /// The union of the visible selection.
    pub selection_union: Rect,
    /// The part of the field that shows text.
    pub visible: Rect,
    /// The text's size, so the candidate window's text matches it.
    pub font_size: f32,
    /// Where [`Self::window`] starts in the text.
    pub window_start: u32,
    /// How many units [`Self::window`] holds.
    pub window_len: u8,
    /// Up to [`Self::WINDOW`] units of the text from `window_start`, around
    /// the marked text's start, else the selection's start.
    pub window: [u16; Self::WINDOW],
    /// The x of each boundary in the window, the one after its last unit
    /// included: `window_len + 1` of them. A boundary inside a grapheme (a
    /// surrogate pair's, a letter's before its accent) takes the grapheme's
    /// start x, as a password field's do, so a point over the grapheme
    /// names its last unit (kui-host's `character_index`).
    pub advances: [f32; Self::WINDOW + 1],
    /// The field hides its text (a password): the host takes its keys in
    /// [`ImeMode::Password`], and the core replaces the window's units
    /// with bullets before the answer leaves the UI thread ([`Self::hide`]).
    /// The field reports the advances of what it draws (its bullets), so
    /// the hidden characters' widths stay on the UI thread too. The mode
    /// rides on the answer: a secure field that answers nothing at some
    /// moment is [`ImeMode::Text`] for that snapshot (every input source,
    /// no secure input), so it answers whenever it has the focus.
    pub secure: bool,
}

impl ImeSnapshotLocal {
    /// The most units the window holds.
    pub const WINDOW: usize = 64;

    /// What a secure answer's window holds in place of each unit.
    pub const BULLET: u16 = 0x2022;

    /// An empty field with its caret at `caret`.
    pub const fn empty(caret: Rect) -> Self {
        let mut advances = [0.0; Self::WINDOW + 1];
        advances[0] = caret.origin.x;
        Self {
            utf16_len: 0,
            selected: Utf16Range::empty(0),
            marked: None,
            revision: 0,
            caret,
            selection_start: caret,
            selection_union: caret,
            visible: caret,
            font_size: 0.0,
            window_start: 0,
            window_len: 0,
            window: [0; Self::WINDOW],
            advances,
            secure: false,
        }
    }

    /// The units in the window.
    pub fn window(&self) -> &[u16] {
        &self.window[..usize::from(self.window_len).min(Self::WINDOW)]
    }

    /// The boundaries' x in the window.
    pub fn advances(&self) -> &[f32] {
        &self.advances[..(usize::from(self.window_len) + 1).min(Self::WINDOW + 1)]
    }

    /// A secure answer's window with each unit a bullet (U+2022), its
    /// length and boundaries kept; any other answer as it is. The core
    /// hides the answer as it gets it, so a password's text never reaches
    /// the host.
    #[must_use]
    pub fn hide(mut self) -> Self {
        if self.secure {
            self.window = [Self::BULLET; Self::WINDOW];
        }
        self
    }

    /// The same answer with every rect and boundary moved by `x` and `y`.
    #[must_use]
    pub fn offset(mut self, x: f32, y: f32) -> Self {
        for rect in [
            &mut self.caret,
            &mut self.selection_start,
            &mut self.selection_union,
            &mut self.visible,
        ] {
            rect.origin.x += x;
            rect.origin.y += y;
        }
        for advance in &mut self.advances {
            *advance += x;
        }
        self
    }
}

/// Where a text input stands in the window's sequence of them.
///
/// The main thread numbers its text inputs from 1 as it sends them. An
/// input that continues a composition names the composition's first
/// input; any other names itself. A focus change, or an unmark the UI side
/// made, ends the compositions that started before it: the UI thread drops
/// their later inputs, and sends every other input to the focus it finds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct TextEntry {
    /// Its number; 0 until it is numbered.
    pub seq: u64,
    /// Its composition's first input: `seq` itself when it starts one or
    /// is not part of one.
    pub comp_start: u64,
}

impl TextEntry {
    /// Not numbered yet: the main thread numbers it as it sends it, as an
    /// input that is part of no composition. One that reaches the UI side
    /// unnumbered is the host's bug: a debug build stops at it, and a
    /// release build drops it, as ended by the first barrier, 0
    /// ([`Self::ended_by`]).
    pub const UNNUMBERED: Self = Self {
        seq: 0,
        comp_start: 0,
    };

    /// An input that starts a composition or is not part of one.
    pub const fn fresh(seq: u64) -> Self {
        Self {
            seq,
            comp_start: seq,
        }
    }

    /// An input that continues the composition `comp_start` began.
    pub const fn continues(seq: u64, comp_start: u64) -> Self {
        Self { seq, comp_start }
    }

    /// Whether a focus change or an unmark at `barrier` ended this input's
    /// composition, so the input is dropped: its composition started at
    /// or before it. A fresh input, numbered past every barrier, never is.
    pub const fn ended_by(self, barrier: u64) -> bool {
        self.comp_start <= barrier
    }
}

/// The range a text input replaces, as the host's text system gave it.
///
/// It carries the `foreign` of the snapshot the host last answered a range
/// from ([`ImeSnapshot::foreign`]). The field honours the range only when
/// that is still its `foreign`: a change the host did not see since moved
/// the text the range points into. Else the input goes where one with no
/// range goes, the marked text or the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImeReplace {
    /// The range, in UTF-16 units, unclamped.
    pub range: Utf16Range,
    /// The `foreign` the range was read against.
    pub foreign: u32,
}

impl ImeReplace {
    /// The range, when it was read against `foreign`.
    pub fn honoured(self, foreign: u32) -> Option<Utf16Range> {
        (self.foreign == foreign).then_some(self.range)
    }
}

/// A text input as a prediction applies it ([`ImePrediction::apply`]):
/// its text's length, not its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImeEdit {
    /// Insert `units` of text in place of `replace`, else of the marked
    /// text, else of the selection; it ends any composition.
    Insert {
        /// The text's length.
        units: u32,
        /// The range it replaces, when the host gave one the field honours.
        replace: Option<Utf16Range>,
    },
    /// Mark `units` of text in the same place, with `selected` (in the
    /// marked text, unclamped) selected; none cancels the composition.
    Mark {
        /// The text's length.
        units: u32,
        /// The selection within the text.
        selected: Utf16Range,
        /// The range it replaces, when the host gave one the field honours.
        replace: Option<Utf16Range>,
    },
    /// End the composition and keep its text.
    Unmark,
}

/// A field's answer as the text inputs sent since its last one predict
/// it: its length, selection, marked range and edit count.
///
/// The UI thread compares a field's new answer with it to count the
/// changes the host did not send ([`ImeSnapshot::foreign`]); the main
/// thread answers the OS from it while its inputs are in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImePrediction {
    /// The text's length.
    pub len: u32,
    /// The selection.
    pub selected: Utf16Range,
    /// The marked text.
    pub marked: Option<Utf16Range>,
    /// The edit count ([`ImeSnapshotLocal::revision`]).
    pub revision: u32,
}

impl ImePrediction {
    /// What `answer` says.
    pub const fn of(answer: &ImeSnapshotLocal) -> Self {
        Self {
            len: answer.utf16_len,
            selected: answer.selected,
            marked: answer.marked,
            revision: answer.revision,
        }
    }

    /// `edit` applied as sent: an insert or a mark replaces its range and
    /// counts one edit, leaving the caret after an insert and the
    /// selection inside a mark; an unmark keeps the text.
    pub fn apply(&mut self, edit: ImeEdit) {
        match edit {
            ImeEdit::Insert { units, replace } => {
                let at = self.replaced(replace);
                self.len = self.len.saturating_sub(at.len()).saturating_add(units);
                self.selected = Utf16Range::empty(at.start.saturating_add(units));
                self.marked = None;
                self.revision = self.revision.wrapping_add(1);
            }
            ImeEdit::Mark {
                units,
                selected,
                replace,
            } => {
                let at = self.replaced(replace);
                self.len = self.len.saturating_sub(at.len()).saturating_add(units);
                if units == 0 {
                    self.selected = Utf16Range::empty(at.start);
                    self.marked = None;
                } else {
                    let (start, end) = (selected.start.min(units), selected.end.min(units));
                    self.selected = Utf16Range::new(
                        at.start.saturating_add(start),
                        at.start.saturating_add(end),
                    );
                    self.marked = Some(Utf16Range::new(at.start, at.start.saturating_add(units)));
                }
                self.revision = self.revision.wrapping_add(1);
            }
            ImeEdit::Unmark => self.marked = None,
        }
    }

    /// The range an insert or a mark replaces: `replace` clamped to the
    /// text, else the marked text, else the selection.
    pub const fn replaced(&self, replace: Option<Utf16Range>) -> Utf16Range {
        match replace {
            Some(range) => {
                let start = if range.start < self.len {
                    range.start
                } else {
                    self.len
                };
                let end = if range.end < self.len {
                    range.end
                } else {
                    self.len
                };
                Utf16Range::new(start, end)
            }
            None => match self.marked {
                Some(marked) => marked,
                None => self.selected,
            },
        }
    }
}

/// How the host routes the window's keys: whether the focused node takes
/// text, and how ([`ImeSnapshot::mode`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImeMode {
    /// The focus takes no text: each key goes to the window whole, with
    /// its text, and the text system is off, so the Character Viewer and
    /// dictation do not target the window.
    #[default]
    Disabled,
    /// The focus edits text: each key goes through the text system first,
    /// which turns it into text, a composition, or an editing command.
    Text,
    /// The focus edits a password ([`ImeSnapshotLocal::secure`]): as
    /// `Text`, with other processes kept from reading the keys (macOS's
    /// secure event input), input sources limited to the Roman ones, and
    /// no text answered.
    Password,
}

/// What the UI thread publishes for the main thread's text client.
///
/// The text inputs the main thread sends are numbered. `seq` says which
/// the snapshot includes; `barrier` and `foreign` say which of the inputs
/// still in flight the UI thread will drop or read differently, so the
/// main thread decides each one's fate as the UI thread does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImeSnapshot {
    /// The focused text node's answer, in window coordinates; `None` when
    /// the focus takes no text.
    pub text: Option<ImeSnapshotLocal>,
    /// The focused text node, as an opaque nonzero value; 0 with none.
    pub owner: u64,
    /// The last text input the UI thread dispatched.
    pub seq: u64,
    /// `seq` at the last focus change or unmark the UI side made: a
    /// composition that started at or before it is over, and the host
    /// discards its marked text when it takes the snapshot. A key the host
    /// takes before that snapshot (a dead key, Tab, then a letter typed
    /// faster than the UI thread stores it) still continues the
    /// composition and is dropped as dead.
    pub barrier: u64,
    /// How many changes to the focused text the main thread did not send
    /// as they were applied: commands, clicks, a program's edits, an input
    /// the field changed, a focus change.
    pub foreign: u32,
    /// Whether the rects are measured: false while the window is
    /// occluded and nothing is shaped.
    pub geometry_ok: bool,
}

impl ImeSnapshot {
    /// How the host routes keys while this snapshot is the latest: by the
    /// owner, and for a password by its answer. The mode rides in the
    /// snapshot it belongs to, so the host never routes by one owner while
    /// it answers from another's.
    #[must_use]
    pub fn mode(&self) -> ImeMode {
        if self.owner == 0 {
            ImeMode::Disabled
        } else if self.text.as_ref().is_some_and(|text| text.secure) {
            ImeMode::Password
        } else {
            ImeMode::Text
        }
    }

    /// No text focus and no input yet.
    pub const NONE: Self = Self {
        text: None,
        owner: 0,
        seq: 0,
        barrier: 0,
        foreign: 0,
        geometry_ok: true,
    };
}

impl Default for ImeSnapshot {
    fn default() -> Self {
        Self::NONE
    }
}

#[cfg(test)]
mod tests {
    use super::{ImeEdit, ImeMode, ImePrediction, ImeSnapshot, ImeSnapshotLocal, TextEntry};
    use crate::{Point, Rect, Size, Utf16Range};

    /// An insert replaces the mark, else the selection, else the range
    /// given (clamped), and leaves the caret after it; a mark selects
    /// inside itself (clamped) and an empty one cancels; an unmark keeps
    /// the text; each insert and mark counts one edit.
    #[test]
    fn a_prediction_applies_each_edit_as_sent() {
        let mut p = ImePrediction {
            len: 10,
            selected: Utf16Range::new(2, 4),
            marked: None,
            revision: 7,
        };
        p.apply(ImeEdit::Insert {
            units: 3,
            replace: None,
        });
        assert_eq!(
            (p.len, p.selected, p.revision),
            (11, Utf16Range::empty(5), 8)
        );
        let selected = Utf16Range::new(1, 9);
        p.apply(ImeEdit::Mark {
            units: 2,
            selected,
            replace: None,
        });
        assert_eq!(p.marked, Some(Utf16Range::new(5, 7)));
        assert_eq!(p.selected, Utf16Range::new(6, 7), "clamped to the mark");
        p.apply(ImeEdit::Mark {
            units: 4,
            selected: Utf16Range::empty(4),
            replace: None,
        });
        assert_eq!((p.len, p.marked), (15, Some(Utf16Range::new(5, 9))));
        p.apply(ImeEdit::Unmark);
        assert_eq!((p.len, p.marked, p.revision), (15, None, 10));
        p.apply(ImeEdit::Insert {
            units: 1,
            replace: Some(Utf16Range::new(14, 40)),
        });
        assert_eq!((p.len, p.selected), (15, Utf16Range::empty(15)), "clamped");
        p.apply(ImeEdit::Mark {
            units: 0,
            selected: Utf16Range::empty(0),
            replace: Some(Utf16Range::new(0, 2)),
        });
        assert_eq!(
            (p.len, p.marked, p.selected),
            (13, None, Utf16Range::empty(0))
        );
        assert_eq!(p.revision, 12);
    }

    /// A barrier ends the compositions that started at or before it; a
    /// fresh input is past it.
    #[test]
    fn a_barrier_ends_the_compositions_before_it() {
        assert!(TextEntry::continues(9, 4).ended_by(4));
        assert!(!TextEntry::continues(9, 5).ended_by(4));
        assert!(!TextEntry::fresh(9).ended_by(8));
    }

    /// The window and its boundaries follow the length, clamped to the
    /// arrays, and an offset moves every rect and boundary.
    #[test]
    fn the_window_follows_its_length_and_moves_with_the_node() {
        let caret = Rect::new(Point::new(4.0, 2.0), Size::new(1.0, 12.0));
        let mut local = ImeSnapshotLocal::empty(caret);
        assert!(local.window().is_empty());
        assert_eq!(local.advances(), &[4.0], "the one boundary is the caret's");
        local.window_len = 3;
        local.window[..3].copy_from_slice(&[0x61, 0x62, 0x63]);
        local.advances[..4].copy_from_slice(&[4.0, 11.0, 18.0, 25.0]);
        assert_eq!(local.window(), &[0x61, 0x62, 0x63]);
        let moved = local.offset(100.0, 50.0);
        assert_eq!(moved.caret.origin, Point::new(104.0, 52.0));
        assert_eq!(moved.selection_start.origin, Point::new(104.0, 52.0));
        assert_eq!(moved.selection_union.origin, Point::new(104.0, 52.0));
        assert_eq!(moved.visible.origin, Point::new(104.0, 52.0));
        assert_eq!(moved.advances(), &[104.0, 111.0, 118.0, 125.0]);
        local.window_len = u8::MAX;
        assert_eq!(local.window().len(), ImeSnapshotLocal::WINDOW);
        assert_eq!(local.advances().len(), ImeSnapshotLocal::WINDOW + 1);
    }

    /// The snapshot stays small enough to copy on each publish.
    #[test]
    fn a_snapshot_is_about_half_a_kilobyte() {
        assert!(
            size_of::<ImeSnapshot>() <= 576,
            "{}",
            size_of::<ImeSnapshot>()
        );
        assert_eq!(ImeSnapshot::default(), ImeSnapshot::NONE);
    }

    /// The mode follows the snapshot: no owner routes nothing through the
    /// text system, an owner does, with or without an answer, and an owner
    /// whose answer is secure takes a password.
    #[test]
    fn the_mode_rides_in_its_snapshot() {
        let field = ImeSnapshotLocal::empty(Rect::new(Point::new(0.0, 0.0), Size::new(1.0, 10.0)));
        let mut snapshot = ImeSnapshot::NONE;
        assert_eq!(snapshot.mode(), ImeMode::Disabled);
        snapshot.owner = 7;
        assert_eq!(snapshot.mode(), ImeMode::Text, "an owner with no answer");
        snapshot.text = Some(field);
        assert_eq!(snapshot.mode(), ImeMode::Text);
        snapshot.text = Some(ImeSnapshotLocal {
            secure: true,
            ..field
        });
        assert_eq!(snapshot.mode(), ImeMode::Password);
        snapshot.owner = 0;
        assert_eq!(
            snapshot.mode(),
            ImeMode::Disabled,
            "no owner, whatever the text"
        );
    }

    /// A secure answer hides every unit of its window behind a bullet and
    /// keeps its length and boundaries; any other answer is kept whole.
    #[test]
    fn a_secure_answer_hides_its_text() {
        let mut field =
            ImeSnapshotLocal::empty(Rect::new(Point::new(0.0, 0.0), Size::new(1.0, 10.0)));
        field.window[..3].copy_from_slice(&[u16::from(b'p'), u16::from(b'w'), 0xd83d]);
        field.window_len = 3;
        field.utf16_len = 3;
        field.advances[..4].copy_from_slice(&[0.0, 5.0, 10.0, 15.0]);
        assert_eq!(field.hide(), field, "not secure");
        let hidden = ImeSnapshotLocal {
            secure: true,
            ..field
        }
        .hide();
        assert_eq!(hidden.window(), [ImeSnapshotLocal::BULLET; 3]);
        assert!(
            hidden
                .window
                .iter()
                .all(|&unit| unit == ImeSnapshotLocal::BULLET)
        );
        assert_eq!((hidden.utf16_len, hidden.advances()), (3, field.advances()));
    }
}
