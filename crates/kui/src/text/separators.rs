//! GPU-17: bidi paragraph separators that cosmic-text does not split on.
//!
//! cosmic-text 0.19 splits a buffer into lines at `\r` and `\n` only, then
//! asserts in `ShapeLine::build` that every bidi paragraph of a line has
//! the direction of its first paragraph. unicode-bidi ends a paragraph at
//! every bidi class-B character, so U+001C..=U+001E, U+0085 and U+2029
//! inside one cosmic line split it into paragraphs, and mixed directions
//! trip the assertion. Release builds abort on it (`panic = "abort"`).
//!
//! [`guard_paragraph_separators`] runs in `shape_buffer`, the one function
//! that hands text to cosmic-text, so every shape (layout, damage, atlas
//! preparation, tessellation, the ellipsis search) is covered. Each
//! separator becomes `\n` in a multi-line style, so it still ends its
//! paragraph, and a space in a single-line style. Every replacement is
//! one byte; [`guarded_byte_index`] maps a byte index of the caller's
//! text onto the guarded text.

use std::borrow::Cow;

/// Whether `c` is a bidi class-B paragraph separator that cosmic-text
/// keeps inside a line. `\n` and `\r` are class B as well, but cosmic-text
/// splits lines at them itself.
pub(crate) const fn is_unsplit_paragraph_separator(c: char) -> bool {
    matches!(c, '\u{001C}'..='\u{001E}' | '\u{0085}' | '\u{2029}')
}

/// `text` with every unsplit paragraph separator replaced by `\n`, or by a
/// space when `single_line`. Borrows `text` when it holds none, which is
/// the common case: no allocation.
pub(crate) fn guard_paragraph_separators(text: &str, single_line: bool) -> Cow<'_, str> {
    if !text.chars().any(is_unsplit_paragraph_separator) {
        return Cow::Borrowed(text);
    }
    let replacement = if single_line { ' ' } else { '\n' };
    Cow::Owned(
        text.chars()
            .map(|c| {
                if is_unsplit_paragraph_separator(c) {
                    replacement
                } else {
                    c
                }
            })
            .collect(),
    )
}

/// The byte index in the guarded text of `byte_index` in `text`: each
/// separator before it shrank to a single byte.
pub(crate) fn guarded_byte_index(text: &str, byte_index: usize) -> usize {
    let removed: usize = text
        .char_indices()
        .take_while(|&(index, _)| index < byte_index)
        .filter(|&(_, c)| is_unsplit_paragraph_separator(c))
        .map(|(_, c)| c.len_utf8() - 1)
        .sum();
    byte_index - removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_class_b_characters_cosmic_text_keeps_are_separators() {
        for c in ['\u{001C}', '\u{001D}', '\u{001E}', '\u{0085}', '\u{2029}'] {
            assert!(is_unsplit_paragraph_separator(c), "{c:?}");
        }
        // cosmic-text splits these itself; U+2028 is class WS.
        for c in ['\n', '\r', '\u{2028}', '\u{001B}', '\u{001F}', 'a', ' '] {
            assert!(!is_unsplit_paragraph_separator(c), "{c:?}");
        }
    }

    #[test]
    fn text_without_a_separator_is_borrowed() {
        for text in ["", "plain", "a\nb", "a\u{2028}b", "\u{05E9}\u{05DC}"] {
            assert!(
                matches!(guard_paragraph_separators(text, false), Cow::Borrowed(_)),
                "{text:?}"
            );
        }
    }

    #[test]
    fn each_separator_becomes_a_newline_or_a_space() {
        let text = "a\u{001C}b\u{001D}c\u{001E}d\u{0085}e\u{2029}f";
        assert_eq!(guard_paragraph_separators(text, false), "a\nb\nc\nd\ne\nf");
        assert_eq!(guard_paragraph_separators(text, true), "a b c d e f");
    }

    #[test]
    fn byte_indices_shift_by_each_separators_extra_bytes() {
        // U+2029 is 3 bytes, U+0085 is 2, U+001C is 1.
        let text = "a\u{2029}b\u{0085}c\u{001C}d";
        let guarded = guard_paragraph_separators(text, false);
        for (index, c) in text.char_indices() {
            let mapped = guarded_byte_index(text, index);
            let expected = if is_unsplit_paragraph_separator(c) {
                '\n'
            } else {
                c
            };
            assert_eq!(guarded[mapped..].chars().next(), Some(expected), "{index}");
        }
        assert_eq!(guarded_byte_index(text, text.len()), guarded.len());
        assert_eq!(guarded_byte_index("plain", 3), 3);
    }
}
