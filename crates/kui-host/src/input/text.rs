//! The text system's input, and the notes its view leaves for the
//! translator.
//!
//! On macOS, while the focus takes text, the window's text view (see
//! `crate::window::text_view`) routes each key through AppKit's text
//! system first. What the system produces arrives here:
//! - text, a composition, or a command raised with no key of its own goes
//!   down the window's channel as [`TextInputEvent`];
//! - a key the system turned into commands goes on to winit, which reports
//!   it as usual, and the view leaves a [`KeyNote`] for it. The translator
//!   takes the note when the key's winit event arrives: it drops the key's
//!   text, which the system did not type, and gives the key its commands.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

pub use kui_types::ImeReplace;
pub use kui_types::TextEntry;
use kui_types::{TextCommand, Utf16Range};

use super::{KeyText, Modifiers};

/// What the view knows of a text input it sends
/// ([`crate::window::text_view::TextHost`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextFrom {
    /// Raised inside a key-down, with these modifiers held: its stamp is
    /// the key's OS time, and at a focus that takes no text an insert goes
    /// as that key.
    pub key: Option<Modifiers>,
    /// The OS time of the key-down that raised it, when the view holds it
    /// (the commit a menu chord makes before its command): the stamp takes
    /// it and reads no current event.
    pub at: Option<KeyTime>,
    /// It continues the composition the view held marked before it.
    pub continues: bool,
}

/// A key-down's OS time.
///
/// Its `NSEvent.timestamp`: seconds since boot on `CACurrentMediaTime`'s
/// clock, as the host's event clock reads it. Zero when the time given was
/// none (negative, NaN or out of range): the clock refuses it and stamps
/// the receipt instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyTime(Duration);

impl KeyTime {
    /// The time `seconds` since boot.
    #[must_use]
    pub fn from_secs(seconds: f64) -> Self {
        Self(Duration::try_from_secs_f64(seconds).unwrap_or(Duration::ZERO))
    }

    /// The seconds since boot.
    #[must_use]
    pub const fn secs(self) -> f64 {
        self.0.as_secs_f64()
    }
}

/// What the host's text system produced for the focused text input.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TextInputEvent {
    /// Insert the text: committed text, which ends any composition.
    Insert {
        /// The text.
        text: KeyText,
        /// The range it replaces, when AppKit gave one.
        replace: Option<ImeReplace>,
    },
    /// The composition's text is now `text`, with `selected` selected in
    /// it, in UTF-16 units as AppKit gave it; empty text cancels the
    /// composition.
    Mark {
        /// The composition's text.
        text: KeyText,
        /// The selection within `text`, unclamped.
        selected: Utf16Range,
        /// The range it replaces, when AppKit gave one.
        replace: Option<ImeReplace>,
    },
    /// Keep the composition's text as typed and end the composition.
    Unmark,
    /// An editing command raised with no key to carry it: a key's second
    /// and later commands, or one raised outside a key.
    Command(TextCommand),
}

/// The note for a key the text view forwards to winit.
///
/// A key the text system turned into commands: drop its text, and give it
/// these commands. The key AppKit sent as `cancelOperation:` (Command-period,
/// [`KeyNote::cancel`]): the translator reports it as Escape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyNote {
    /// The key's virtual key code (macOS `keyCode`), from which winit makes
    /// the key's physical key.
    pub code: u32,
    /// The commands it maps to, in order, at most [`KeyNote::COMMANDS`]:
    /// the first rides on the key's own event, and the rest follow it as
    /// [`TextInputEvent::Command`]. None when the system's commands were
    /// all unmapped ones (`insertNewline:`, `noop:`): the key goes on with
    /// no text and no command.
    pub commands: [Option<TextCommand>; KeyNote::COMMANDS],
    /// Whether AppKit sent the key as `cancelOperation:`, the platform's
    /// cancel (Command-period): the translator reports it, its repeats and
    /// its release as Escape.
    pub cancel: bool,
}

impl KeyNote {
    /// The most commands a key carries. A key bound to more mapped
    /// commands (a user key binding with a list of four) keeps the first
    /// three.
    pub const COMMANDS: usize = 3;

    /// The note for key `code`, with no command yet.
    pub const fn new(code: u32) -> Self {
        Self {
            code,
            commands: [None; Self::COMMANDS],
            cancel: false,
        }
    }

    /// The note for key `code` that AppKit sent as `cancelOperation:`
    /// (Command-period): no text, no command, and reported as Escape.
    pub const fn cancel(code: u32) -> Self {
        Self {
            cancel: true,
            ..Self::new(code)
        }
    }

    /// Add `command` after the others; false when the note is full and it
    /// was not added.
    pub fn push(&mut self, command: TextCommand) -> bool {
        match self.commands.iter_mut().find(|slot| slot.is_none()) {
            Some(slot) => {
                *slot = Some(command);
                true
            }
            None => false,
        }
    }
}

/// The notes the text view leaves for the translator (module doc). Main
/// thread only: the view and the translator share one, by `Rc`.
///
/// The translator takes a key's note when the key's winit event arrives:
/// inside the view's forward, or later when winit queued the event because
/// its handler was already running (a re-entrant dispatch). Keys arrive in
/// the order the view forwarded them, so a key takes the oldest note that
/// is its own, and any older note goes: its key would have come first. A
/// key forwarded whole has none, and leaves the notes in place.
#[derive(Clone, Debug)]
pub struct KeyNotes(Rc<RefCell<VecDeque<KeyNote>>>);

impl Default for KeyNotes {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyNotes {
    /// The notes held before the oldest goes: a note's key arrives in the
    /// forward or in winit's queue, so more than one waits only while
    /// winit defers, and a note whose key never came cannot pile up.
    pub const HELD: usize = 4;

    /// No note, with room for [`Self::HELD`].
    pub fn new() -> Self {
        Self(Rc::new(RefCell::new(VecDeque::with_capacity(Self::HELD))))
    }

    /// Leave `note` after the others; when [`Self::HELD`] wait, the oldest
    /// goes first.
    pub fn push(&self, note: KeyNote) {
        let mut notes = self.0.borrow_mut();
        if notes.len() == Self::HELD {
            notes.pop_front();
        }
        notes.push_back(note);
    }

    /// The note for a pressed key: the oldest note whose code `is_key`.
    /// The notes before it go, as notes whose keys never came (a key winit
    /// reported under another code).
    pub fn take(&self, is_key: impl Fn(u32) -> bool) -> Option<KeyNote> {
        let mut notes = self.0.borrow_mut();
        let at = notes.iter().position(|note| is_key(note.code))?;
        notes.drain(..at);
        notes.pop_front()
    }

    /// How many notes wait.
    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }

    /// Whether no note waits.
    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use kui_types::{EditDirection, EditUnit};

    use super::*;

    const fn moves(unit: EditUnit) -> TextCommand {
        TextCommand::Move {
            dir: EditDirection::Left,
            unit,
            extend: false,
        }
    }

    /// A note keeps its commands in order and refuses a fourth.
    #[test]
    fn a_note_keeps_three_commands_in_order() {
        let mut note = KeyNote::new(123);
        assert_eq!(note.commands, [None; 3]);
        for unit in [EditUnit::Grapheme, EditUnit::Word, EditUnit::Line] {
            assert!(note.push(moves(unit)));
        }
        assert!(!note.push(TextCommand::SelectAll), "a fourth is refused");
        assert_eq!(
            note.commands,
            [
                Some(moves(EditUnit::Grapheme)),
                Some(moves(EditUnit::Word)),
                Some(moves(EditUnit::Line))
            ]
        );
    }

    /// A key takes its own note, in order: a key forwarded whole in between
    /// leaves the notes, and a note whose key never came goes when a later
    /// noted key takes its own.
    #[test]
    fn a_key_takes_its_own_note_and_older_ones_go() {
        let notes = KeyNotes::new();
        let shared = notes.clone();
        let is = |code: u32| move |note: u32| note == code;
        assert_eq!(notes.take(is(1)), None, "no note");
        shared.push(KeyNote::new(1));
        shared.push(KeyNote::new(2));
        shared.push(KeyNote::new(3));
        assert_eq!(notes.take(is(9)), None, "a key forwarded whole has none");
        assert_eq!(notes.len(), 3, "and leaves them");
        assert_eq!(notes.take(is(1)), Some(KeyNote::new(1)));
        assert_eq!(
            notes.take(is(3)),
            Some(KeyNote::new(3)),
            "2's key never came"
        );
        assert!(notes.is_empty(), "2's note went with it");
    }

    /// Past the notes held, the oldest goes, and the allocation made at
    /// the start is enough.
    #[test]
    fn past_the_notes_held_the_oldest_goes() {
        let notes = KeyNotes::new();
        let capacity = notes.0.borrow().capacity();
        assert!(capacity >= KeyNotes::HELD);
        for code in 0..=u32::try_from(KeyNotes::HELD).unwrap() {
            notes.push(KeyNote::new(code));
        }
        assert_eq!(notes.len(), KeyNotes::HELD);
        assert_eq!(notes.take(|code| code == 0), None, "the oldest went");
        assert_eq!(notes.take(|code| code == 1), Some(KeyNote::new(1)));
        assert_eq!(notes.0.borrow().capacity(), capacity, "no growth");
    }
}
