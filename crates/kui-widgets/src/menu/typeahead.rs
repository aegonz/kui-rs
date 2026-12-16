//! Type-ahead in an open menu (design 1.4 §5.5): letters jump to the first
//! label that starts with them, ignoring case. A gap of more than
//! [`TYPE_AHEAD_GAP`] between two keys starts the word again; the gap is
//! read from the keys' own times, so no timer runs. The same letter again
//! goes to the next label that starts with it, round to the first. A space
//! is a letter while a word is being typed.

use std::time::{Duration, Instant};

/// The longest pause between two keys of one word.
pub const TYPE_AHEAD_GAP: Duration = Duration::from_secs(1);

/// The most characters a word keeps; later ones are not added.
const LONGEST: usize = 24;

/// The word typed so far, and when its last key came: kept in the rows'
/// body, inline.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TypeAhead {
    chars: [char; LONGEST],
    len: u8,
    last: Option<Instant>,
}

/// Where a typed key sends the keys' row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Typed {
    /// To this row.
    Row(usize),
    /// Nowhere: no label starts with the word. The key is still taken.
    NoMatch,
}

impl TypeAhead {
    /// Whether a word is being typed at `at`: one has a letter, and its
    /// last key came at most [`TYPE_AHEAD_GAP`] before `at`. A space is
    /// then a letter.
    pub(crate) fn typing(&self, at: Instant) -> bool {
        self.len > 0
            && self
                .last
                .is_some_and(|last| at.saturating_duration_since(last) <= TYPE_AHEAD_GAP)
    }

    /// Forget the word: a key that is no letter ends it.
    pub(crate) fn clear(&mut self) {
        self.len = 0;
        self.last = None;
    }

    /// The key `c`, at `at`, with the keys' row at `current`: where it
    /// sends that row among `count` rows whose labels `label` gives, of
    /// which only those `selectable` can be reached.
    pub(crate) fn typed<'l>(
        &mut self,
        c: char,
        at: Instant,
        current: Option<usize>,
        count: usize,
        label: impl Fn(usize) -> &'l str,
        selectable: impl Fn(usize) -> bool,
    ) -> Typed {
        if !self.typing(at) {
            self.len = 0;
        }
        self.last = Some(at);
        if usize::from(self.len) < LONGEST {
            self.chars[usize::from(self.len)] = c;
            self.len += 1;
        }
        let word = &self.chars[..usize::from(self.len)];
        // The same letter again: the next label that starts with it, after
        // the keys' row, round to the first.
        let (word, from) = if word.len() > 1 && word.iter().all(|&w| same(w, word[0])) {
            (&word[..1], current.map_or(0, |row| row + 1))
        } else {
            (word, 0)
        };
        (0..count)
            .map(|i| (from + i) % count)
            .find(|&row| selectable(row) && starts(label(row), word))
            .map_or(Typed::NoMatch, Typed::Row)
    }
}

/// Whether `a` and `b` are one letter, ignoring case.
fn same(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

/// Whether `label` starts with `word`, ignoring case.
fn starts(label: &str, word: &[char]) -> bool {
    let mut label = label.chars().flat_map(char::to_lowercase);
    word.iter()
        .flat_map(|c| c.to_lowercase())
        .all(|w| label.next() == Some(w))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{TypeAhead, Typed};

    const LABELS: [&str; 6] = ["Open", "New", "New Window", "new yard", "Edit", "Exit"];

    fn typed(ahead: &mut TypeAhead, c: char, at: Instant, current: Option<usize>) -> Typed {
        ahead.typed(c, at, current, LABELS.len(), |row| LABELS[row], |_| true)
    }

    fn ms(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    /// E2b-1: "ne" within 1 s finds "New"; after 1.1 s, "e" starts again
    /// and finds "Edit"; the same letter cycles, round to the first;
    /// "new y" keeps the space, so it finds "new yard".
    #[test]
    fn a_word_finds_its_label_and_a_pause_starts_again() {
        let start = Instant::now();
        let mut ahead = TypeAhead::default();
        assert_eq!(typed(&mut ahead, 'n', start, None), Typed::Row(1));
        assert_eq!(
            typed(&mut ahead, 'E', ms(start, 900), Some(1)),
            Typed::Row(1)
        );
        assert_eq!(
            typed(&mut ahead, 'e', ms(start, 2000), Some(1)),
            Typed::Row(4),
            "a new word"
        );
        assert_eq!(
            typed(&mut ahead, 'e', ms(start, 2300), Some(4)),
            Typed::Row(5),
            "the next E"
        );
        assert_eq!(
            typed(&mut ahead, 'E', ms(start, 2600), Some(5)),
            Typed::Row(4),
            "round again"
        );
        let mut ahead = TypeAhead::default();
        let mut row = None;
        for (c, i) in "new y".chars().zip(0_u64..) {
            let at = ms(start, 200 * i);
            assert!(i == 0 || ahead.typing(at), "a word is being typed at {c:?}");
            if let Typed::Row(to) = typed(&mut ahead, c, at, row) {
                row = Some(to);
            }
        }
        assert_eq!(row, Some(3), "the space is a letter");
        assert!(!ahead.typing(ms(start, 800 + 1001)), "a pause ends it");
    }

    /// A row that cannot be picked is passed over, and a word no label
    /// starts with sends the row nowhere.
    #[test]
    fn rows_that_cannot_be_picked_are_passed_over() {
        let start = Instant::now();
        let mut ahead = TypeAhead::default();
        let open = |row: usize| row != 1;
        let found = ahead.typed('n', start, None, LABELS.len(), |row| LABELS[row], open);
        assert_eq!(found, Typed::Row(2), "New is off");
        let mut ahead = TypeAhead::default();
        assert_eq!(typed(&mut ahead, 'z', start, None), Typed::NoMatch);
    }
}
