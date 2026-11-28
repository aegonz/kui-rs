//! What the main thread's text client answers from.
//!
//! The snapshot the UI thread last published ([`ImeSnapshot`]), with the
//! text inputs the main thread sent since that the snapshot does not
//! include yet. Platform-free; the macOS text view keeps one.
//!
//! **Held inputs.** Each insert, mark and unmark the text view sends is
//! held until a snapshot includes it: its `seq` at or below the
//! snapshot's. A command is not held: no answer depends on it, and the
//! snapshot's `foreign` counts what it changes.
//!
//! **Answers** are the snapshot's with the held inputs applied by the
//! rules the UI thread predicts with ([`ImePrediction`]), so the ranges,
//! the length and the substrings are exact for the main thread's own
//! inputs. A held input's replacement range counts only when it was sent
//! with the snapshot's `foreign`, as the UI thread decides. A rect inside
//! text the snapshot has not shaped is the caret's.
//!
//! **Fate.** A snapshot's barrier ends the compositions that started at or
//! before it ([`TextEntry::ended_by`]): the held inputs that continue one
//! go, as the UI thread drops them, and when it ends the main thread's own
//! composition, [`ImeOverlay::take`] says to discard the marked text. A
//! composition that started after the barrier goes on.
//!
//! **Order.** Held inputs drain by `seq` alone, never by an owner change.
//! A snapshot's barrier and `seq` never go back (checked in debug builds).
//!
//! **Costs.** Sending holds one entry (no allocation up to
//! [`ImeOverlay::HELD`] in flight); an answer applies each held input once;
//! a substring copies the snapshot's window of at most 64 units.

use std::collections::VecDeque;

use kui_types::{ImeEdit, ImePrediction, ImeSnapshot, Point, Rect, Size, TextEntry, Utf16Range};

use crate::input::{KeyText, TextInputEvent};

/// A text input sent that no snapshot includes yet.
#[derive(Debug, Clone)]
struct Held {
    entry: TextEntry,
    edit: ImeEdit,
    /// Its text, for substrings.
    text: KeyText,
    /// The `foreign` its replacement range was read against.
    foreign: u32,
}

/// What a snapshot asks of the main thread ([`ImeOverlay::take`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Took {
    /// It ended the main thread's composition: discard the marked text.
    pub discard: bool,
    /// It differs from the last one: the OS should ask for the
    /// characters' rects again.
    pub changed: bool,
}

/// The main thread's text client state (module doc).
#[derive(Debug)]
pub struct ImeOverlay {
    /// The last snapshot taken.
    snapshot: ImeSnapshot,
    /// The inputs sent that it does not include, oldest first.
    held: VecDeque<Held>,
    /// The main thread's last mark, while it has marked text: its
    /// `comp_start` is the composition's first input.
    composition: Option<TextEntry>,
    /// The `foreign` of the snapshot the last range or index answer came
    /// from.
    answered: u32,
    /// The window's units with the held inputs applied, for a substring.
    window: Vec<u16>,
}

impl Default for ImeOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl ImeOverlay {
    /// The inputs in flight it holds before its list allocates.
    pub const HELD: usize = 16;

    /// No snapshot taken and nothing held.
    pub fn new() -> Self {
        Self {
            snapshot: ImeSnapshot::NONE,
            held: VecDeque::with_capacity(Self::HELD),
            composition: None,
            answered: 0,
            window: Vec::with_capacity(2 * kui_types::ImeSnapshotLocal::WINDOW),
        }
    }

    /// The text view sent `input`, numbered `entry`: hold it, and follow the
    /// main thread's composition.
    pub fn sent(&mut self, entry: TextEntry, input: &TextInputEvent) {
        let units = |text: &str| u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX);
        let (edit, text, replace) = match input {
            TextInputEvent::Insert { text, replace } => (
                ImeEdit::Insert {
                    units: units(text),
                    replace: replace.map(|replace| replace.range),
                },
                text.clone(),
                *replace,
            ),
            TextInputEvent::Mark {
                text,
                selected,
                replace,
            } => (
                ImeEdit::Mark {
                    units: units(text),
                    selected: *selected,
                    replace: replace.map(|replace| replace.range),
                },
                text.clone(),
                *replace,
            ),
            TextInputEvent::Unmark => (ImeEdit::Unmark, KeyText::default(), None),
            TextInputEvent::Command(_) => return,
        };
        // A mark names its composition's first input; an insert, an unmark
        // or an empty mark ends the composition.
        self.composition = match edit {
            ImeEdit::Mark { units, .. } if units > 0 => Some(entry),
            _ => None,
        };
        self.held.push_back(Held {
            entry,
            edit,
            text,
            foreign: replace.map_or(self.answered, |replace| replace.foreign),
        });
    }

    /// Take a newer snapshot: drain the inputs it includes, drop those whose
    /// composition its barrier ended, and say whether it ended the main
    /// thread's own and whether anything changed.
    pub fn take(&mut self, snapshot: ImeSnapshot) -> Took {
        if snapshot == self.snapshot {
            return Took::default();
        }
        debug_assert!(
            snapshot.seq >= self.snapshot.seq && snapshot.barrier >= self.snapshot.barrier,
            "a snapshot went back: {snapshot:?} after {:?}",
            self.snapshot
        );
        while self
            .held
            .front()
            .is_some_and(|held| held.entry.seq <= snapshot.seq)
        {
            self.held.pop_front();
        }
        self.held
            .retain(|held| !held.entry.ended_by(snapshot.barrier));
        let discard = self
            .composition
            .is_some_and(|start| start.ended_by(snapshot.barrier));
        if discard {
            self.composition = None;
        }
        self.snapshot = snapshot;
        Took {
            discard,
            changed: true,
        }
    }

    /// The main thread discarded its marked text on its own (the text
    /// system turned off).
    pub fn discarded(&mut self) {
        self.composition = None;
    }

    /// The last snapshot taken.
    pub const fn snapshot(&self) -> &ImeSnapshot {
        &self.snapshot
    }

    /// How many inputs are in flight.
    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// The `foreign` the last range or index answer came from: what an
    /// input sent now carries with its replacement range.
    pub const fn answered(&self) -> u32 {
        self.answered
    }

    /// `held`'s edit as the UI thread will apply it: its replacement range
    /// only when it was sent with the snapshot's `foreign`.
    fn honoured(&self, held: &Held) -> ImeEdit {
        let matches = held.foreign == self.snapshot.foreign;
        match held.edit {
            ImeEdit::Insert { units, replace } => ImeEdit::Insert {
                units,
                replace: replace.filter(|_| matches),
            },
            ImeEdit::Mark {
                units,
                selected,
                replace,
            } => ImeEdit::Mark {
                units,
                selected,
                replace: replace.filter(|_| matches),
            },
            ImeEdit::Unmark => ImeEdit::Unmark,
        }
    }

    /// The field's length, selection and marked text with the held inputs
    /// applied; `None` with no text focus.
    pub fn prediction(&self) -> Option<ImePrediction> {
        let mut prediction = ImePrediction::of(self.snapshot.text.as_ref()?);
        for held in &self.held {
            prediction.apply(self.honoured(held));
        }
        Some(prediction)
    }

    /// The selection, for the OS (a range answer).
    pub fn selected_range(&mut self) -> Option<Utf16Range> {
        self.answered = self.snapshot.foreign;
        self.prediction().map(|prediction| prediction.selected)
    }

    /// The marked text, for the OS (a range answer).
    pub fn marked_range(&mut self) -> Option<Utf16Range> {
        self.answered = self.snapshot.foreign;
        self.prediction().and_then(|prediction| prediction.marked)
    }

    /// The units of `range` that the window around the selection holds,
    /// the held inputs applied, and the range they cover; `None` when the
    /// range does not meet the window, and for a password field, whose held
    /// inputs are as typed. A substring given is a range answer.
    pub fn substring(&mut self, range: Utf16Range) -> Option<(&[u16], Utf16Range)> {
        let text = self.snapshot.text.as_ref().filter(|text| !text.secure)?;
        self.window.clear();
        self.window.extend_from_slice(text.window());
        let mut start = text.window_start;
        let mut prediction = ImePrediction::of(text);
        for held in &self.held {
            let edit = self.honoured(held);
            let units = || held.text.encode_utf16();
            if let ImeEdit::Insert { replace, .. } | ImeEdit::Mark { replace, .. } = edit {
                let at = prediction.replaced(replace);
                let end = start.saturating_add(len_u32(&self.window));
                if at.end <= start && at.start < start {
                    // Wholly before the window: it moves.
                    let units = u32::try_from(units().count()).unwrap_or(u32::MAX);
                    start = start.saturating_sub(at.len()).saturating_add(units);
                } else if at.start <= end {
                    // In it, or across one of its ends: the window keeps
                    // what is left of it and the new text.
                    let from = at.start.max(start);
                    let to = at.end.min(end);
                    let (from, to) = ((from - start) as usize, (to.max(from) - start) as usize);
                    self.window.splice(from..to, units());
                    start = start.min(at.start);
                }
            }
            prediction.apply(edit);
        }
        let end = start.saturating_add(len_u32(&self.window));
        if misses(range, start, end) {
            return None;
        }
        self.answered = self.snapshot.foreign;
        let (from, to) = (range.start.max(start), range.end.min(end));
        let units = &self.window[(from - start) as usize..(to.max(from) - start) as usize];
        Some((units, Utf16Range::new(from, to.max(from))))
    }

    /// The rect of `range`'s first line, in window coordinates, and the
    /// range it covers: from the boundaries when the snapshot shaped it,
    /// else the selection's start; the caret's while inputs are in flight
    /// or nothing is measured. `None` with no text focus.
    pub fn first_rect(&self, range: Utf16Range) -> Option<(Rect, Utf16Range)> {
        let text = self.snapshot.text.as_ref()?;
        let len = self.prediction().map_or(0, |prediction| prediction.len);
        let clamped = Utf16Range::new(range.start.min(len), range.end.min(len));
        if !self.held.is_empty() || !self.snapshot.geometry_ok {
            return Some((text.caret, clamped));
        }
        let start = text.window_start;
        let end = start.saturating_add(len_u32(text.window()));
        if misses(range, start, end) {
            return Some((text.selection_start, Utf16Range::empty(text.selected.start)));
        }
        let from = range.start.max(start);
        let to = range.end.min(end).max(from);
        let advances = text.advances();
        let x = |at: u32| advances[((at - start) as usize).min(advances.len() - 1)];
        // Right to left, the boundaries' x falls as the index rises.
        let (a, b) = (x(from), x(to));
        let rect = Rect::new(
            Point::new(a.min(b), text.caret.origin.y),
            Size::new((b - a).abs(), text.caret.size.height),
        );
        Some((rect, Utf16Range::new(from, to)))
    }

    /// The index of the character under `at`, in window coordinates: one
    /// in the window's shaped text, inside the field's visible part; `None`
    /// elsewhere, and while inputs are in flight. An index given is an
    /// answer a replacement range may be read against.
    pub fn character_index(&mut self, at: Point) -> Option<u32> {
        let text = self.snapshot.text.as_ref()?;
        if !self.held.is_empty() || !self.snapshot.geometry_ok || !text.visible.contains(at) {
            return None;
        }
        let advances = text.advances();
        let i = advances
            .windows(2)
            .position(|pair| pair[0].min(pair[1]) <= at.x && at.x < pair[0].max(pair[1]))?;
        let index = text.window_start.saturating_add(u32::try_from(i).ok()?);
        self.answered = self.snapshot.foreign;
        Some(index)
    }

    /// The union of the visible selection, in window coordinates; the
    /// caret's while inputs are in flight or nothing is measured, as
    /// [`Self::first_rect`]. `None` with no text focus.
    pub fn selection_union(&self) -> Option<Rect> {
        let text = self.snapshot.text.as_ref()?;
        let measured = self.held.is_empty() && self.snapshot.geometry_ok;
        Some(if measured {
            text.selection_union
        } else {
            text.caret
        })
    }

    /// The part of the field that shows text, in window coordinates.
    /// `None` with no text focus.
    pub fn visible(&self) -> Option<Rect> {
        self.snapshot.text.as_ref().map(|text| text.visible)
    }

    /// Where the system puts its accessory at the caret (the input
    /// source's indicator, dictation's glyph): [`Accessory::Caret`] while
    /// the field shows the caret, or with no text focus; else the edge of
    /// the field's visible part on the caret's side.
    pub fn accessory(&self) -> Accessory {
        self.snapshot
            .text
            .as_ref()
            .map_or(Accessory::Caret, |text| accessory(text.caret, text.visible))
    }
}

/// Where the system's accessory at the caret goes ([`ImeOverlay::accessory`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accessory {
    /// At the caret, where the system places it.
    Caret,
    /// At the visible part's left edge: the caret is scrolled out to the
    /// left.
    Left,
    /// At its top edge.
    Top,
    /// At its right edge.
    Right,
    /// At its bottom edge.
    Bottom,
}

/// Where the accessory goes for `caret` in a field showing `visible`: at
/// the caret while the two meet, even at an edge only; else on the side
/// the caret lies past, across first (a single-line field scrolls across).
fn accessory(caret: Rect, visible: Rect) -> Accessory {
    if caret.max_x() < visible.origin.x {
        Accessory::Left
    } else if caret.origin.x > visible.max_x() {
        Accessory::Right
    } else if caret.max_y() < visible.origin.y {
        Accessory::Top
    } else if caret.origin.y > visible.max_y() {
        Accessory::Bottom
    } else {
        Accessory::Caret
    }
}

/// Whether `range` misses the window `start..end`: an empty range may sit
/// at either end, and a non-empty one must share a unit with it.
const fn misses(range: Utf16Range, start: u32, end: u32) -> bool {
    if range.is_empty() {
        range.end < start || range.start > end
    } else {
        range.end <= start || range.start >= end
    }
}

/// A buffer's length in units, saturated.
fn len_u32(units: &[u16]) -> u32 {
    u32::try_from(units.len()).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use kui_types::{ImeSnapshotLocal, Point, Rect, Size, TextEntry, Utf16Range};

    use super::{Accessory, ImeOverlay, ImeSnapshot, Took};
    use crate::input::{ImeReplace, KeyText, TextInputEvent};

    /// A field showing `text` whole, each unit 7 points wide, its caret at
    /// `caret`; the snapshot includes the inputs to `seq`.
    fn field(text: &str, caret: u32, seq: u64) -> ImeSnapshot {
        let units: Vec<u16> = text.encode_utf16().collect();
        let n = units.len();
        let x = |i: u32| 7.0 * f32::from(u16::try_from(i).unwrap());
        let caret_rect = Rect::new(Point::new(x(caret), 0.0), Size::new(1.0, 10.0));
        let mut local = ImeSnapshotLocal::empty(caret_rect);
        local.utf16_len = u32::try_from(n).unwrap();
        local.selected = Utf16Range::empty(caret);
        local.window_len = u8::try_from(n).unwrap();
        local.window[..n].copy_from_slice(&units);
        for i in 0..=n {
            local.advances[i] = x(u32::try_from(i).unwrap());
        }
        local.visible = Rect::new(Point::new(0.0, 0.0), Size::new(200.0, 10.0));
        ImeSnapshot {
            text: Some(local),
            owner: 1,
            seq,
            barrier: 0,
            foreign: 0,
            geometry_ok: true,
        }
    }

    fn mark(text: &str, at: u32) -> TextInputEvent {
        TextInputEvent::Mark {
            text: KeyText::new(text),
            selected: Utf16Range::empty(at),
            replace: None,
        }
    }

    fn insert(text: &str) -> TextInputEvent {
        TextInputEvent::Insert {
            text: KeyText::new(text),
            replace: None,
        }
    }

    /// Press-and-hold: a held key's letter is inserted, the accent menu
    /// reads it back (the selection after it, the letter itself) while the
    /// insert is in flight, and the accent replaces it by range. A range
    /// read against an older `foreign` goes at the caret instead, as the
    /// UI thread will apply it.
    #[test]
    fn press_and_hold_replaces_the_letter_in_flight() {
        let mut overlay = ImeOverlay::new();
        overlay.take(field("ab", 2, 0));
        overlay.sent(TextEntry::fresh(1), &insert("e"));
        assert_eq!(overlay.selected_range(), Some(Utf16Range::empty(3)));
        let (units, range) = overlay.substring(Utf16Range::new(2, 3)).unwrap();
        assert_eq!(
            (String::from_utf16(units).unwrap(), range),
            ("e".to_owned(), Utf16Range::new(2, 3))
        );
        let accent = TextInputEvent::Insert {
            text: KeyText::new("é"),
            replace: Some(ImeReplace {
                range: Utf16Range::new(2, 3),
                foreign: overlay.answered(),
            }),
        };
        overlay.sent(TextEntry::fresh(2), &accent);
        let prediction = overlay.prediction().unwrap();
        assert_eq!(
            (prediction.len, prediction.selected),
            (3, Utf16Range::empty(3))
        );
        let (units, _) = overlay.substring(Utf16Range::new(0, 3)).unwrap();
        assert_eq!(String::from_utf16(units).unwrap(), "abé");
        // A click moved the text before the snapshot came: the range is
        // stale, and the accent goes at the caret.
        overlay.take(ImeSnapshot {
            foreign: 1,
            ..field("abe", 3, 1)
        });
        let prediction = overlay.prediction().unwrap();
        assert_eq!(
            (prediction.len, prediction.selected),
            (4, Utf16Range::empty(4))
        );
    }

    /// The answers are the snapshot's with the inputs in flight applied,
    /// exact for the main thread's own text; a snapshot that includes them
    /// drains them, and the rects come from its boundaries again.
    #[test]
    fn held_inputs_answer_until_a_snapshot_includes_them() {
        let mut overlay = ImeOverlay::new();
        let took = overlay.take(field("ab", 2, 0));
        assert_eq!(
            took,
            Took {
                discard: false,
                changed: true
            }
        );
        assert_eq!(overlay.take(field("ab", 2, 0)), Took::default(), "the same");
        overlay.sent(TextEntry::fresh(1), &mark("か", 1));
        assert_eq!(overlay.marked_range(), Some(Utf16Range::new(2, 3)));
        assert_eq!(overlay.selected_range(), Some(Utf16Range::empty(3)));
        overlay.sent(TextEntry::continues(2, 1), &insert("火"));
        overlay.sent(
            TextEntry::fresh(3),
            &TextInputEvent::Command(kui_types::TextCommand::SelectAll),
        );
        assert_eq!(overlay.held(), 2, "a command is not held");
        assert_eq!(overlay.marked_range(), None);
        let (units, range) = overlay.substring(Utf16Range::new(0, 9)).unwrap();
        assert_eq!(String::from_utf16(units).unwrap(), "ab火");
        assert_eq!(range, Utf16Range::new(0, 3));
        let caret = overlay.snapshot().text.unwrap().caret;
        let (rect, _) = overlay.first_rect(Utf16Range::new(0, 1)).unwrap();
        assert_eq!(rect, caret, "unshaped text in flight: the caret's");
        assert_eq!(overlay.character_index(Point::new(8.0, 5.0)), None);
        let took = overlay.take(field("ab火", 3, 3));
        assert_eq!(
            took,
            Took {
                discard: false,
                changed: true
            }
        );
        assert_eq!(overlay.held(), 0);
        let (rect, range) = overlay.first_rect(Utf16Range::new(1, 2)).unwrap();
        assert_eq!(
            (rect.origin.x, rect.size.width, range),
            (7.0, 7.0, Utf16Range::new(1, 2))
        );
        assert_eq!(overlay.character_index(Point::new(8.0, 5.0)), Some(1));
        assert_eq!(overlay.character_index(Point::new(8.0, 50.0)), None);
        assert_eq!(
            overlay.substring(Utf16Range::new(5, 6)),
            None,
            "past the window"
        );
        let start = overlay.snapshot().text.unwrap().selection_start;
        let (rect, range) = overlay.first_rect(Utf16Range::new(5, 6)).unwrap();
        assert_eq!(
            (rect, range),
            (start, Utf16Range::empty(3)),
            "the selection's start"
        );
    }

    /// A barrier at or past the main thread's composition drops its inputs
    /// in flight and discards it; a composition started after the barrier
    /// goes on.
    #[test]
    fn a_barrier_drops_an_ended_composition_and_discards_it() {
        let mut overlay = ImeOverlay::new();
        overlay.take(field("", 0, 0));
        overlay.sent(TextEntry::fresh(1), &mark("a", 1));
        overlay.sent(TextEntry::continues(2, 1), &mark("ab", 2));
        // The focus moved (Tab) after the core dispatched input 1.
        let moved = ImeSnapshot {
            owner: 2,
            barrier: 1,
            ..field("a", 1, 1)
        };
        assert!(overlay.take(moved).discard);
        assert_eq!(overlay.held(), 0, "input 2 continued the ended composition");
        overlay.sent(TextEntry::fresh(3), &mark("x", 1));
        let later = ImeSnapshot { seq: 2, ..moved };
        assert_eq!(
            overlay.take(later),
            Took {
                discard: false,
                changed: true
            }
        );
        assert_eq!(overlay.held(), 1, "a fresh composition goes on");
        assert_eq!(overlay.marked_range(), Some(Utf16Range::new(1, 2)));
    }

    /// The substring follows an input in flight before the window: the
    /// window moves.
    #[test]
    fn the_substring_follows_an_input_before_the_window() {
        let mut overlay = ImeOverlay::new();
        let mut snapshot = field("cdef", 0, 0);
        let text = snapshot.text.as_mut().unwrap();
        (text.utf16_len, text.window_start, text.selected) = (12, 8, Utf16Range::empty(2));
        overlay.take(snapshot);
        overlay.sent(TextEntry::fresh(1), &insert("xyz"));
        let (units, range) = overlay.substring(Utf16Range::new(11, 13)).unwrap();
        assert_eq!(
            (String::from_utf16(units).unwrap(), range),
            ("cd".to_owned(), Utf16Range::new(11, 13))
        );
        assert_eq!(
            overlay.substring(Utf16Range::new(0, 5)),
            None,
            "before the window"
        );
    }

    /// The window after one held insert that replaces `replace`, for a
    /// field of 12 units whose window holds `window` from `start`; read
    /// over the whole field.
    fn window_after(
        window: &str,
        start: u32,
        replace: (u32, u32),
        text: &str,
    ) -> (String, Utf16Range) {
        let mut overlay = ImeOverlay::new();
        let mut snapshot = field(window, 0, 0);
        let local = snapshot.text.as_mut().unwrap();
        (local.utf16_len, local.window_start, local.selected) =
            (12, start, Utf16Range::empty(start));
        overlay.take(snapshot);
        let input = TextInputEvent::Insert {
            text: KeyText::new(text),
            replace: Some(ImeReplace {
                range: Utf16Range::new(replace.0, replace.1),
                foreign: 0,
            }),
        };
        overlay.sent(TextEntry::fresh(1), &input);
        let (units, range) = overlay.substring(Utf16Range::new(0, 12)).unwrap();
        (String::from_utf16(units).unwrap(), range)
    }

    /// An insert across an end of the window keeps the part of the window
    /// it leaves and the new text, and the window starts at the insert's
    /// start when that is earlier.
    #[test]
    fn the_substring_follows_an_insert_across_the_window_ends() {
        // The window holds "cdef" at 4..8.
        assert_eq!(
            window_after("cdef", 4, (2, 6), "XY"),
            ("XYef".to_owned(), Utf16Range::new(2, 6)),
            "across the start"
        );
        assert_eq!(
            window_after("cdef", 4, (6, 10), "Z"),
            ("cdZ".to_owned(), Utf16Range::new(4, 7)),
            "across the end"
        );
        assert_eq!(
            window_after("cdef", 4, (3, 9), "W"),
            ("W".to_owned(), Utf16Range::new(3, 4)),
            "over the whole window"
        );
        assert_eq!(
            window_after("", 5, (5, 5), "ab"),
            ("ab".to_owned(), Utf16Range::new(5, 7)),
            "into an empty window"
        );
    }

    /// A non-empty range beside the window misses it: no substring, and
    /// the first rect falls back to the selection's start. An empty range
    /// at either end meets it.
    #[test]
    fn a_range_beside_the_window_misses_it() {
        let mut overlay = ImeOverlay::new();
        let mut snapshot = field("cdef", 0, 0);
        snapshot.foreign = 5;
        let text = snapshot.text.as_mut().unwrap();
        (text.utf16_len, text.window_start, text.selected) = (12, 4, Utf16Range::empty(6));
        text.selection_start = Rect::new(Point::new(14.0, 0.0), Size::new(0.0, 10.0));
        overlay.take(snapshot);
        for (range, at) in [
            (Utf16Range::new(8, 10), "after"),
            (Utf16Range::new(2, 4), "before"),
        ] {
            assert_eq!(overlay.substring(range), None, "{at}");
            assert_eq!(overlay.answered(), 0, "no substring, no answer");
            let (rect, covered) = overlay.first_rect(range).unwrap();
            assert_eq!(
                (rect.origin.x, covered),
                (14.0, Utf16Range::empty(6)),
                "{at}"
            );
        }
        for at in [4, 8] {
            let (units, covered) = overlay.substring(Utf16Range::empty(at)).unwrap();
            assert_eq!((units.len(), covered), (0, Utf16Range::empty(at)));
        }
        assert_eq!(overlay.answered(), 5, "a substring given");
    }

    /// Right to left, a range's rect has a positive width, and the
    /// character under a point is found between falling boundaries; that
    /// answer is one a replacement range is read against. With the text
    /// unmeasured, the caret answers.
    #[test]
    fn right_to_left_text_measures_and_unmeasured_text_answers_the_caret() {
        let mut overlay = ImeOverlay::new();
        let mut snapshot = field("abc", 0, 0);
        snapshot.foreign = 3;
        let text = snapshot.text.as_mut().unwrap();
        for i in 0..=3_u16 {
            text.advances[usize::from(i)] = 21.0 - 7.0 * f32::from(i);
        }
        overlay.take(snapshot);
        assert_eq!(overlay.answered(), 0, "nothing answered yet");
        assert_eq!(overlay.character_index(Point::new(15.0, 50.0)), None);
        assert_eq!(overlay.answered(), 0, "no index, no answer");
        let (rect, covered) = overlay.first_rect(Utf16Range::new(0, 1)).unwrap();
        assert_eq!(
            (rect.origin.x, rect.size.width, covered),
            (14.0, 7.0, Utf16Range::new(0, 1))
        );
        assert_eq!(overlay.character_index(Point::new(15.0, 5.0)), Some(0));
        assert_eq!(overlay.answered(), 3, "an index answer");
        assert_eq!(overlay.character_index(Point::new(1.0, 5.0)), Some(2));
        let mut unmeasured = field("abc", 1, 0);
        (unmeasured.foreign, unmeasured.geometry_ok) = (3, false);
        overlay.take(unmeasured);
        let (rect, covered) = overlay.first_rect(Utf16Range::new(0, 2)).unwrap();
        assert_eq!((rect.origin.x, covered), (7.0, Utf16Range::new(0, 2)));
        assert_eq!(overlay.character_index(Point::new(8.0, 5.0)), None);
    }

    /// The selection's union is the snapshot's while it is measured and
    /// nothing is in flight, else the caret's; with no text focus there is
    /// none, and the accessory sits at the caret.
    #[test]
    fn the_selection_union_is_the_carets_until_measured() {
        let mut overlay = ImeOverlay::new();
        assert_eq!(overlay.selection_union(), None);
        assert_eq!(overlay.visible(), None);
        assert_eq!(overlay.accessory(), Accessory::Caret);
        let mut snapshot = field("abc", 1, 0);
        let union = Rect::new(Point::new(7.0, 0.0), Size::new(14.0, 10.0));
        snapshot.text.as_mut().unwrap().selection_union = union;
        overlay.take(snapshot);
        assert_eq!(overlay.selection_union(), Some(union));
        assert_eq!(
            overlay.visible(),
            Some(Rect::new(Point::new(0.0, 0.0), Size::new(200.0, 10.0)))
        );
        overlay.sent(TextEntry::fresh(1), &insert("d"));
        let caret = snapshot.text.unwrap().caret;
        assert_eq!(overlay.selection_union(), Some(caret), "an input in flight");
        snapshot.seq = 1;
        snapshot.geometry_ok = false;
        overlay.take(snapshot);
        assert_eq!(overlay.selection_union(), Some(caret), "nothing measured");
    }

    /// The accessory sits at the caret while the field shows it, and at
    /// the edge on the caret's side once it is scrolled out, across first.
    #[test]
    fn a_caret_scrolled_out_puts_the_accessory_at_the_edge() {
        let visible = Rect::new(Point::new(10.0, 10.0), Size::new(100.0, 20.0));
        let at = |x: f32, y: f32| {
            let mut snapshot = field("", 0, 0);
            let text = snapshot.text.as_mut().unwrap();
            (text.caret, text.visible) =
                (Rect::new(Point::new(x, y), Size::new(1.0, 10.0)), visible);
            let mut overlay = ImeOverlay::new();
            overlay.take(snapshot);
            overlay.accessory()
        };
        // The field shows x 10 to 110 and y 10 to 30; the caret is 1 by 10.
        assert_eq!(at(50.0, 15.0), Accessory::Caret);
        assert_eq!(at(10.0, 15.0), Accessory::Caret, "at the left edge");
        assert_eq!(at(9.0, 15.0), Accessory::Caret, "touching it");
        assert_eq!(at(8.5, 15.0), Accessory::Left);
        assert_eq!(at(109.0, 15.0), Accessory::Caret, "at the right edge");
        assert_eq!(at(110.0, 15.0), Accessory::Caret, "flush past it");
        assert_eq!(at(110.5, 15.0), Accessory::Right);
        assert_eq!(at(50.0, 0.0), Accessory::Caret, "touching the top");
        assert_eq!(at(50.0, -0.5), Accessory::Top);
        assert_eq!(at(50.0, 30.0), Accessory::Caret, "touching the bottom");
        assert_eq!(at(50.0, 30.5), Accessory::Bottom);
        assert_eq!(at(2.0, 40.0), Accessory::Left, "across first");
        assert_eq!(at(120.0, -20.0), Accessory::Right, "across first");
    }

    /// A password field answers no substring, whatever the view's mode
    /// says: its window is bullets, but an input in flight is held as
    /// typed, and a substring would splice it in. The same field not
    /// secure answers both (the control).
    #[test]
    fn a_password_answers_no_substring() {
        let answers = |secure: bool| {
            let mut snapshot = field("ab", 2, 0);
            let text = snapshot.text.as_mut().unwrap();
            text.secure = secure;
            let mut overlay = ImeOverlay::new();
            overlay.take(ImeSnapshot {
                text: Some(text.hide()),
                ..snapshot
            });
            let quiet = overlay.substring(Utf16Range::new(0, 2)).is_some();
            overlay.sent(TextEntry::fresh(1), &insert("c"));
            let held = overlay
                .substring(Utf16Range::new(0, 3))
                .map(|(units, _)| String::from_utf16(units).unwrap());
            (quiet, held)
        };
        assert_eq!(answers(true), (false, None));
        assert_eq!(answers(false), (true, Some("abc".to_owned())));
    }
}
