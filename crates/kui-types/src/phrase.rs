//! A fixed word that an app shows, as a constant ([`Phrase`]).

use core::fmt;

/// A fixed word or sentence that an app shows, held by a constant: a
/// menu's title, an item's.
///
/// `Copy`, 16 bytes, no heap. [`plain`] makes one, also in a `const`. A
/// constant that holds a word takes a `Phrase` and not a `&str`: it is
/// opaque, so it can come to hold a word with its translations while every
/// constant that takes one stays as it is written. Two plain phrases are
/// equal when their words are.
#[derive(Clone, Copy)]
pub struct Phrase {
    source: &'static str,
}

// By hand and not derived, so that a phrase never stands in a `match`'s
// pattern: one with translations will not be known by its text alone.
impl PartialEq for Phrase {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl Eq for Phrase {}

impl Phrase {
    /// The words as they stand in the app's code, whatever language is
    /// shown: what a check at build time reads and, while KUI has no
    /// languages, what the menu bar shows. A `const fn`.
    pub const fn source(self) -> &'static str {
        self.source
    }
}

impl fmt::Debug for Phrase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.source, f)
    }
}

/// `text` as a [`Phrase`] that is never translated: every word of an app in
/// one language, and a name that is the same in each.
///
/// ```
/// use kui_types::{Phrase, plain};
///
/// const NEW: Phrase = plain("New Expense");
/// assert_eq!(NEW.source(), "New Expense");
/// ```
pub const fn plain(text: &'static str) -> Phrase {
    Phrase { source: text }
}

#[cfg(test)]
mod tests {
    use super::{Phrase, plain};

    /// A phrase rides in constants and in props: 16 bytes; two plain ones
    /// are equal by their words, and a debug line shows the text.
    #[test]
    fn a_phrase_is_its_words() {
        const NEW: Phrase = plain("New Expense");
        assert_eq!(size_of::<Phrase>(), 16);
        assert_eq!(NEW, plain("New Expense"));
        assert_ne!(NEW, plain("New expense"), "the control");
        assert_eq!(format!("{NEW:?}"), "\"New Expense\"");
    }
}
