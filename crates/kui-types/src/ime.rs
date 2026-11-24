//! What the host's text client answers the OS from: the focused text
//! field's state as the UI thread last published it.
//!
//! The UI thread asks the focused text node for an [`ImeSnapshotLocal`],
//! moves it into window coordinates and publishes it as an
//! [`ImeSnapshot`], with the sequence fields that tell the main thread
//! which of its own text inputs the snapshot already includes. Both are
//! plain `Copy` values of fixed size, so a publish copies about half a
//! kilobyte and allocates nothing.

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
    /// included: `window_len + 1` of them.
    pub advances: [f32; Self::WINDOW + 1],
}

impl ImeSnapshotLocal {
    /// The most units the window holds.
    pub const WINDOW: usize = 64;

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
    /// unnumbered is dropped.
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
    /// composition that started at or before it is over. The host does not
    /// yet end its own composition at a rise, so a key typed after one in
    /// the middle of a composition (a dead key, Tab, then a letter) still
    /// continues the composition and is dropped as dead (a known gap).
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
    use super::{ImeSnapshot, ImeSnapshotLocal};
    use crate::{Point, Rect, Size};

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
}
