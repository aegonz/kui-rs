//! The editing command a key asks for, by AppKit's default bindings.
//!
//! [`text_command`] copies the bindings of macOS's standard key-binding
//! table for the keys a single-line Latin field needs: Left and Right,
//! alone, with Option (a word) or Command (the line), and with Shift to
//! extend; Home and End; Backspace and Fn-Delete, alone and with Option,
//! and Backspace with Command. Command-A selects all here too: for a
//! window whose bar has no Edit menu, for the headless harness, and
//! whenever Edit's Select All is greyed (as before the text view is the
//! first responder), since a greyed item leaves its chord to the window.
//! An enabled Select All takes the chord and sends
//! [`super::Command::SelectAll`] instead, which a focus that takes text
//! gets as this same command and any other focus as
//! [`super::Event::Command`].
//!
//! Once the host's text view picks a key's command from AppKit, which
//! honours the user's own bindings, [`super::Event::Key`] carries it. This
//! table is the fallback for a key that carries none.

use kui_types::{EditDirection, EditUnit, TextCommand};

use super::{Key, Modifiers, NamedKey};

/// The editing command `key` asks for with `modifiers` held, or None when
/// it asks for none and the key goes on as it is.
///
/// Up, Down, Return, Escape and Tab ask for none: a single-line field lets
/// them bubble. Neither does Option and Command together, which the
/// standard table leaves unbound, nor a key with Control held: the
/// standard table's Control rows (Control-Left and -Right to a line's
/// ends, Control-Backspace deleting by decomposing) are not copied, and
/// Mission Control takes Control-Left and -Right by default. Shift extends
/// a move and does nothing to a delete, as on macOS.
#[must_use]
pub fn text_command(key: Key, modifiers: Modifiers) -> Option<TextCommand> {
    if modifiers.contains(Modifiers::CONTROL) {
        return None;
    }
    let extend = modifiers.contains(Modifiers::SHIFT);
    let unit = match (
        modifiers.contains(Modifiers::ALT),
        modifiers.contains(Modifiers::SUPER),
    ) {
        (false, false) => EditUnit::Grapheme,
        (true, false) => EditUnit::Word,
        (false, true) => EditUnit::Line,
        (true, true) => return None,
    };
    let Key::Named(named) = key else {
        let select_all = matches!(key, Key::Character('a' | 'A'));
        return (select_all && unit == EditUnit::Line && !extend).then_some(TextCommand::SelectAll);
    };
    let (dir, unit) = match (named, unit) {
        (NamedKey::ArrowLeft, unit) => (EditDirection::Left, unit),
        (NamedKey::ArrowRight, unit) => (EditDirection::Right, unit),
        (NamedKey::Home, EditUnit::Grapheme) => (EditDirection::Backward, EditUnit::Document),
        (NamedKey::End, EditUnit::Grapheme) => (EditDirection::Forward, EditUnit::Document),
        (NamedKey::Backspace, unit) => {
            return Some(TextCommand::Delete {
                dir: EditDirection::Backward,
                unit,
            });
        }
        (NamedKey::Delete, EditUnit::Grapheme | EditUnit::Word) => {
            return Some(TextCommand::Delete {
                dir: EditDirection::Forward,
                unit,
            });
        }
        _ => return None,
    };
    Some(TextCommand::Move { dir, unit, extend })
}

#[cfg(test)]
mod tests {
    use kui_types::EditDirection::{Backward, Forward, Left, Right};
    use kui_types::EditUnit::{Document, Grapheme, Line, Word};

    use super::*;

    const NONE: Modifiers = Modifiers::NONE;
    const SHIFT: Modifiers = Modifiers::SHIFT;
    const ALT: Modifiers = Modifiers::ALT;
    const CMD: Modifiers = Modifiers::SUPER;

    fn named(key: NamedKey, modifiers: Modifiers) -> Option<TextCommand> {
        text_command(Key::Named(key), modifiers)
    }

    const fn moves(dir: EditDirection, unit: EditUnit, extend: bool) -> TextCommand {
        TextCommand::Move { dir, unit, extend }
    }

    const fn deletes(dir: EditDirection, unit: EditUnit) -> TextCommand {
        TextCommand::Delete { dir, unit }
    }

    /// Left and Right move by a grapheme, a word with Option and to the
    /// line's end with Command, on the screen's side; Shift extends.
    #[test]
    fn arrows_move_by_their_modifiers_unit() {
        let rows = [
            (
                NamedKey::ArrowLeft,
                NONE,
                Some(moves(Left, Grapheme, false)),
            ),
            (
                NamedKey::ArrowRight,
                NONE,
                Some(moves(Right, Grapheme, false)),
            ),
            (NamedKey::ArrowLeft, ALT, Some(moves(Left, Word, false))),
            (
                NamedKey::ArrowRight,
                ALT | SHIFT,
                Some(moves(Right, Word, true)),
            ),
            (
                NamedKey::ArrowLeft,
                CMD | SHIFT,
                Some(moves(Left, Line, true)),
            ),
            (NamedKey::ArrowRight, CMD, Some(moves(Right, Line, false))),
            (
                NamedKey::ArrowLeft,
                SHIFT,
                Some(moves(Left, Grapheme, true)),
            ),
        ];
        for (key, modifiers, want) in rows {
            assert_eq!(named(key, modifiers), want, "{key:?} {modifiers:?}");
        }
    }

    /// Home and End go to the text's ends, Shift extending; with Option or
    /// Command they are unbound.
    #[test]
    fn home_and_end_go_to_the_ends() {
        assert_eq!(
            named(NamedKey::Home, NONE),
            Some(moves(Backward, Document, false))
        );
        assert_eq!(
            named(NamedKey::End, SHIFT),
            Some(moves(Forward, Document, true))
        );
        assert_eq!(named(NamedKey::Home, ALT), None);
        assert_eq!(named(NamedKey::End, CMD), None);
    }

    /// Backspace deletes a grapheme, a word with Option and to the line's
    /// start with Command; Fn-Delete deletes forward, a word with Option;
    /// Shift changes nothing.
    #[test]
    fn deletes_take_their_modifiers_unit() {
        let rows = [
            (NamedKey::Backspace, NONE, Some(deletes(Backward, Grapheme))),
            (
                NamedKey::Backspace,
                SHIFT,
                Some(deletes(Backward, Grapheme)),
            ),
            (NamedKey::Backspace, ALT, Some(deletes(Backward, Word))),
            (
                NamedKey::Backspace,
                CMD | SHIFT,
                Some(deletes(Backward, Line)),
            ),
            (NamedKey::Delete, NONE, Some(deletes(Forward, Grapheme))),
            (NamedKey::Delete, ALT, Some(deletes(Forward, Word))),
            (NamedKey::Delete, SHIFT, Some(deletes(Forward, Grapheme))),
            (NamedKey::Delete, ALT | SHIFT, Some(deletes(Forward, Word))),
            (NamedKey::Delete, CMD, None),
        ];
        for (key, modifiers, want) in rows {
            assert_eq!(named(key, modifiers), want, "{key:?} {modifiers:?}");
        }
    }

    /// Command-A selects all; A alone, with Shift or with Option does not.
    #[test]
    fn command_a_selects_all() {
        for key in [Key::Character('a'), Key::Character('A')] {
            assert_eq!(text_command(key, CMD), Some(TextCommand::SelectAll));
        }
        let none = [NONE, SHIFT, ALT, CMD | SHIFT];
        for modifiers in none {
            assert_eq!(
                text_command(Key::Character('a'), modifiers),
                None,
                "{modifiers:?}"
            );
        }
        assert_eq!(text_command(Key::Character('b'), CMD), None);
    }

    /// The keys a single-line field lets bubble, Control with anything,
    /// and Option with Command, ask for nothing.
    #[test]
    fn other_keys_ask_for_nothing() {
        let bubble = [
            NamedKey::ArrowUp,
            NamedKey::ArrowDown,
            NamedKey::Enter,
            NamedKey::Escape,
            NamedKey::Tab,
            NamedKey::Space,
        ];
        for key in bubble {
            assert_eq!(named(key, NONE), None, "{key:?}");
        }
        let control = Modifiers::CONTROL;
        assert_eq!(named(NamedKey::ArrowLeft, control), None);
        assert_eq!(named(NamedKey::Backspace, control | SHIFT), None);
        assert_eq!(text_command(Key::Character('a'), control | CMD), None);
        assert_eq!(named(NamedKey::ArrowRight, ALT | CMD), None);
        assert_eq!(text_command(Key::Unidentified, NONE), None);
    }
}
