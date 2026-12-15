//! Search that ignores case, accents and width (design note §3.9), with no
//! allocation.
//!
//! Text is folded one character at a time, through a table generated from
//! macOS's own folding (`CFStringFold`, insensitive to case, diacritics and
//! width, with no locale), so a search matches what Finder's does: `Café`,
//! `CAFE` and `cafe` with a combining accent are all `cafe`, fullwidth
//! `ＡＢＣ` is `abc`, `ß` is `ss`, `ﬁ` is `fi`. The table is data and serves
//! every platform; [`GENERATED_ON`] names the OS that made it.
//!
//! **Marks.** A combining mark folds as the OS folds it in context. After a
//! letter whose fold is Latin, Greek or Cyrillic (any base whose fold
//! begins below U+0510) every mark folds to nothing: `e` + U+0301 is `e`.
//! After any other base the marks are part of the letter and stay (a Thai
//! vowel sign, a Devanagari vowel sign, Arabic harakat, the kana voiced
//! mark), except that an accent of the combining diacritical marks
//! (U+0300-U+036F, U+0483-U+0489) right after a base that folds to itself
//! is dropped. At the start of a text a mark folds as a letter.
//!
//! **A limit.** Where macOS also puts several kept marks in canonical order
//! (after one base, or at the start of a text), KUI keeps the order they
//! are written in. Text typed in an order other than the canonical one then
//! folds apart from the same text normalized: Arabic ba, shadda, fatha
//! (U+0628 U+0651 U+064E, as typed) is not ba, fatha, shadda (U+0628 U+064E
//! U+0651, as stored after normalization), where Finder finds one with the
//! other. Text in one order on both sides folds alike, and Latin, Greek and
//! Cyrillic drop their marks, so they never meet it.
//!
//! [`Needle`] finds a folded query in a text in one pass; [`eq`] and
//! [`cmp`] compare two texts folded (for sorted columns, the raw order
//! breaking ties); [`chars`] gives a text's folded characters. None of them
//! allocates. Language-tailored collation, kana equivalence, Han variants
//! and transliteration are out of scope.

use std::cmp::Ordering;

mod table;

/// The OS whose folding the table holds (`macOS 27.2.0`). A table made on
/// another version may differ in a few characters; kui-host's
/// `fold_table_matches_os` test reports them.
pub const GENERATED_ON: &str = table::GENERATED_ON;

// The encoding, as the generator wrote it with the table: a value outside
// the surrogates is the one character a character folds to; the surrogates
// name an expansion (`EXPAND..KEEPS`), a base that keeps its marks
// (`KEEPS`) and the four kinds of mark.
use table::{
    ACCENT, ACCENT_FORMS, BLOCK_BITS, EXPAND, KEEPS, LATIN_END, MARK, MARK_FORMS, STRIP_END,
};

/// The BMP's 64-character blocks in `table::INDEX`.
const BMP_BLOCKS: usize = 0x1_0000 >> BLOCK_BITS;

/// A character's value: `None` when it folds to itself and keeps nothing
/// special.
#[inline]
fn value(c: char) -> Option<u16> {
    let cp = c as u32;
    if cp < LATIN_END {
        let v = table::LATIN[cp as usize];
        return (u32::from(v) != cp).then_some(v);
    }
    let (lo, hi) = if cp < 0x1_0000 {
        let block = (cp >> BLOCK_BITS) as usize;
        (
            usize::from(table::INDEX[block]),
            usize::from(table::INDEX[block + 1]),
        )
    } else {
        (usize::from(table::INDEX[BMP_BLOCKS]), table::KEYS.len())
    };
    let keys = table::KEYS.get(lo..hi)?;
    let i = keys.binary_search(&cp).ok()?;
    table::VALUES.get(lo + i).copied()
}

/// What a value folds to: one character, or an expansion's characters.
#[inline]
fn decode(v: u16) -> Folded {
    if (EXPAND..KEEPS).contains(&v) {
        let i = usize::from(v - EXPAND);
        let start = usize::from(table::START[i]);
        let end = usize::from(table::START[i + 1]);
        Folded::Many(&table::POOL[start..end])
    } else {
        // Outside the surrogates, so a character.
        Folded::One(char::from_u32(u32::from(v)).unwrap_or(char::REPLACEMENT_CHARACTER))
    }
}

/// What a character folds to: one character, or several (or one past
/// U+FFFF) from the table's pool.
#[derive(Clone, Copy)]
enum Folded {
    One(char),
    Many(&'static [char]),
}

impl Folded {
    const fn first(self) -> char {
        match self {
            Self::One(c) => c,
            Self::Many([first, ..]) => *first,
            Self::Many([]) => char::REPLACEMENT_CHARACTER,
        }
    }
}

/// Whether `c`, the first character of a text, may fold to a first
/// character that is ASCII there: an ASCII character, a Latin letter with
/// an accent (`É`, `ß`), a ligature (`ﬁ`), a fullwidth form (`Ａ`), `≠`.
/// When it is `false`, `c` at the start of a text never folds alike with an
/// ASCII character there (`€`, `ł`, `₹`), so the parser's currency tokens
/// compare no folds. The table's `ASCII_INITIAL` holds the characters from
/// U+0250, as the generator found them.
#[inline]
pub(crate) fn may_start_ascii(c: char) -> bool {
    let cp = c as u32;
    if cp < LATIN_END {
        return cp < 0x80 || decode(table::LATIN[cp as usize]).first().is_ascii();
    }
    // The runs are sorted: the last that starts at or before `cp`.
    let runs = &table::ASCII_INITIAL;
    let i = runs.partition_point(|&(lo, _)| lo <= cp);
    i > 0 && cp <= runs[i - 1].1
}

/// A mark's own forms: its fold alone at the start of a text, and its form
/// kept after a base (a canonical decomposition).
fn forms(c: char) -> Option<(u16, u16)> {
    let i = table::FORMS.binary_search_by_key(&c, |&(m, _, _)| m).ok()?;
    let (_, alone, kept) = table::FORMS[i];
    Some((alone, kept))
}

/// What the marks after a character do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// At the start of the text: a mark folds as a letter.
    Start,
    /// After a Latin, Greek or Cyrillic base: every mark folds to nothing.
    Strip,
    /// After a base that folds to itself: an accent right after it folds to
    /// nothing; any other mark is kept.
    Plain,
    /// After a base that folds to another character, or a kept mark: marks
    /// are kept.
    Keep,
}

/// The state after a base that folds to `first` and more: whether it
/// changed.
#[inline]
const fn after(first: char, changed: bool) -> State {
    let f = first as u32;
    if f != 0 && f < STRIP_END {
        State::Strip
    } else if changed {
        State::Keep
    } else {
        State::Plain
    }
}

/// Folds `c` after `state`: what it folds to here (nothing for a dropped
/// mark), and the state after it. Out of line and by value, so a caller's
/// iterator stays in registers.
#[inline(never)]
fn fold_one(c: char, state: State) -> (Option<Folded>, State) {
    let cp = c as u32;
    if cp < LATIN_END && cp != 0 {
        // No mark is Latin (`latin_values_are_folds`).
        let folded = decode(table::LATIN[cp as usize]);
        return (Some(folded), after(folded.first(), true));
    }
    let Some(v) = value(c) else {
        return (Some(Folded::One(c)), after(c, false));
    };
    match v {
        MARK | ACCENT | MARK_FORMS | ACCENT_FORMS => fold_mark(c, v, state),
        KEEPS => (Some(Folded::One(c)), State::Keep),
        _ => {
            let folded = decode(v);
            (Some(folded), after(folded.first(), true))
        }
    }
}

/// A mark after `state`: dropped, kept or, at the start, folded as a
/// letter.
fn fold_mark(c: char, v: u16, state: State) -> (Option<Folded>, State) {
    match state {
        State::Strip => return (None, State::Strip),
        State::Plain if v == ACCENT || v == ACCENT_FORMS => return (None, State::Keep),
        State::Start | State::Plain | State::Keep => {}
    }
    let own = if v == MARK_FORMS || v == ACCENT_FORMS {
        forms(c)
    } else {
        None
    };
    if state == State::Start {
        let folded = own.map_or(Folded::One(c), |(alone, _)| decode(alone));
        let first = folded.first();
        return (Some(folded), after(first, first != c));
    }
    let kept = own.map_or(Folded::One(c), |(_, kept)| decode(kept));
    (Some(kept), State::Keep)
}

/// A text's folded characters, in order (see [`chars`]).
#[derive(Clone, Debug)]
pub struct Chars<'a> {
    text: std::str::Chars<'a>,
    /// The rest of an expansion begun.
    pending: &'static [char],
    state: State,
    /// The text's length in bytes, for [`Self::offset`].
    len: usize,
}

/// `text`'s folded characters: what [`Needle`], [`eq`] and [`cmp`]
/// compare. Allocates nothing.
#[must_use]
pub fn chars(text: &str) -> Chars<'_> {
    Chars {
        text: text.chars(),
        pending: &[],
        state: State::Start,
        len: text.len(),
    }
}

impl Chars<'_> {
    /// The bytes of the text read so far.
    pub(crate) fn offset(&self) -> usize {
        self.len - self.text.as_str().len()
    }

    /// Whether the last character given is not the last of its
    /// character's fold (`s` of `ß`).
    pub(crate) const fn inside(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Reads past the marks that fold to nothing next (an accent after a
    /// letter), so a match ends after them.
    pub(crate) fn skip_dropped(&mut self) {
        if self.inside() {
            return;
        }
        loop {
            let mut ahead = self.text.clone();
            let Some(c) = ahead.next() else { return };
            let (None, state) = fold_one(c, self.state) else {
                return;
            };
            self.text = ahead;
            self.state = state;
        }
    }
}

impl Iterator for Chars<'_> {
    type Item = char;

    #[inline]
    fn next(&mut self) -> Option<char> {
        if let Some((&first, rest)) = self.pending.split_first() {
            self.pending = rest;
            return Some(first);
        }
        loop {
            let c = self.text.next()?;
            let cp = c as u32;
            // Inline, the common case: a Latin letter folding to one
            // character (`fold_one`'s Latin path, without the call).
            if cp < LATIN_END && cp != 0 {
                let v = table::LATIN[cp as usize];
                if v < EXPAND {
                    // `after`: a Latin character that folds to itself is
                    // below `STRIP_END`; `Ⱥ` folds past it.
                    self.state = if u32::from(v) < STRIP_END {
                        State::Strip
                    } else {
                        State::Keep
                    };
                    return Some(char::from_u32(u32::from(v)).unwrap_or(c));
                }
            }
            let (folded, state) = fold_one(c, self.state);
            self.state = state;
            match folded {
                None => {}
                Some(Folded::One(f)) => return Some(f),
                Some(Folded::Many(many)) => {
                    if let Some((&first, rest)) = many.split_first() {
                        self.pending = rest;
                        return Some(first);
                    }
                }
            }
        }
    }
}

/// The folded characters of an ASCII text: its letters in lower case
/// (`table_folds_ascii_to_lower_case` holds the table to that).
fn ascii(text: &str) -> impl Iterator<Item = char> + '_ {
    text.bytes().map(|b| char::from(b.to_ascii_lowercase()))
}

/// Whether `a` and `b` fold alike (`Straße` and `STRASSE`).
#[must_use]
pub fn eq(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    chars(a).eq(chars(b))
}

/// `a` and `b` in folded order (`apple` before `Zebra`), their raw order
/// (by code point) breaking a tie, so only equal texts compare equal.
#[must_use]
pub fn cmp(a: &str, b: &str) -> Ordering {
    let folded = if a.is_ascii() && b.is_ascii() {
        ascii(a).cmp(ascii(b))
    } else {
        chars(a).cmp(chars(b))
    };
    folded.then_with(|| a.cmp(b))
}

/// A query folded once, found in texts in one pass each with no allocation
/// (Knuth-Morris-Pratt over the folded characters).
#[derive(Clone, Debug)]
pub struct Needle {
    folded: [char; Self::MAX],
    /// For each prefix of `folded`, the length of its longest proper prefix
    /// that is also its suffix: where a match resumes after a mismatch.
    resume: [u8; Self::MAX],
    len: u8,
    /// Every folded character is ASCII.
    ascii: bool,
}

impl Needle {
    /// The most folded characters a query holds.
    pub const MAX: usize = 64;

    /// `query` folded; `None` when it folds to more than [`Self::MAX`]
    /// characters.
    #[must_use]
    pub fn new(query: &str) -> Option<Self> {
        let mut folded = ['\0'; Self::MAX];
        let mut len = 0;
        for c in chars(query) {
            *folded.get_mut(len)? = c;
            len += 1;
        }
        let mut resume = [0_u8; Self::MAX];
        let mut k = 0;
        for i in 1..len {
            while k > 0 && folded[i] != folded[k] {
                k = usize::from(resume[k - 1]);
            }
            if folded[i] == folded[k] {
                k += 1;
            }
            resume[i] = k as u8;
        }
        Some(Self {
            folded,
            resume,
            len: len as u8,
            ascii: folded[..len].iter().all(char::is_ascii),
        })
    }

    /// Whether the query folds to nothing (it is then found everywhere).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether `haystack`, folded, holds the query folded.
    #[must_use]
    pub fn found_in(&self, haystack: &str) -> bool {
        if self.len == 0 {
            return true;
        }
        if haystack.is_ascii() {
            // An ASCII text folds to ASCII only.
            return self.ascii && self.scan_ascii(haystack.as_bytes());
        }
        self.scan(chars(haystack))
    }

    /// [`Self::scan`] over an ASCII text: where no match is under way, the
    /// bytes that cannot start one are skipped eight at a time.
    fn scan_ascii(&self, haystack: &[u8]) -> bool {
        let len = usize::from(self.len);
        // The query is ASCII here (`self.ascii`): its first character is
        // a byte.
        let Ok(first) = u8::try_from(self.folded[0]) else {
            return false;
        };
        let mut k = 0;
        let mut i = 0;
        while i < haystack.len() {
            if k == 0 {
                let Some(at) = next_start(haystack, i, first) else {
                    return false;
                };
                k = 1;
                i = at + 1;
            } else {
                let h = char::from(haystack[i].to_ascii_lowercase());
                // `k` stays below `len`, at most `MAX`: the mask only
                // spares the bounds checks.
                while k > 0 && self.folded[k & (Self::MAX - 1)] != h {
                    k = usize::from(self.resume[(k - 1) & (Self::MAX - 1)]);
                }
                k += usize::from(self.folded[k & (Self::MAX - 1)] == h);
                i += 1;
            }
            if k == len {
                return true;
            }
        }
        false
    }

    #[inline]
    fn scan(&self, haystack: impl Iterator<Item = char>) -> bool {
        let len = usize::from(self.len);
        // Most characters match nothing: compared with the first in a
        // register, they wait on no load of the last one's state.
        let first = self.folded[0];
        let mut k = 0;
        for h in haystack {
            if k == 0 {
                k = usize::from(h == first);
            } else {
                // `k` stays below `len`, at most `MAX`: the mask only
                // spares the bounds checks.
                while k > 0 && self.folded[k & (Self::MAX - 1)] != h {
                    k = usize::from(self.resume[(k - 1) & (Self::MAX - 1)]);
                }
                k += usize::from(self.folded[k & (Self::MAX - 1)] == h);
            }
            if k == len {
                return true;
            }
        }
        false
    }
}

/// The first byte from `from` that folds to `first` (an ASCII character,
/// lower case if a letter), read eight bytes a word: a letter matches
/// in either case, any other byte only as itself.
#[inline]
fn next_start(haystack: &[u8], from: usize, first: u8) -> Option<usize> {
    const ONES: u64 = u64::from_ne_bytes([0x01; 8]);
    const HIGHS: u64 = u64::from_ne_bytes([0x80; 8]);
    // A lower-case letter `l` is `b | 0x20` for `b` its two cases only (bit
    // 0x20 set in `l`); any other byte is compared as written.
    let case_bit = if first.is_ascii_lowercase() { 0x20 } else { 0 };
    let case = u64::from_ne_bytes([case_bit; 8]);
    let want = u64::from_ne_bytes([first; 8]);
    let (words, tail) = haystack.get(from..)?.as_chunks::<8>();
    let mut at = from;
    for &word in words {
        let x = (u64::from_le_bytes(word) | case) ^ want;
        // A byte of `x` is zero where the text's byte folds to `first`.
        // The lowest flag is exact: a false one only follows a true one.
        let zero = x.wrapping_sub(ONES) & !x & HIGHS;
        if zero != 0 {
            return Some(at + (zero.trailing_zeros() / 8) as usize);
        }
        at += 8;
    }
    tail.iter()
        .position(|&b| b | case_bit == first)
        .map(|i| at + i)
}

#[cfg(test)]
mod tests {
    use super::{BMP_BLOCKS, EXPAND, KEEPS, LATIN_END, chars, may_start_ascii, table};

    /// §6.1's memory row: the table's arrays take at most 48 KB.
    #[test]
    fn the_table_takes_at_most_48_kb() {
        let bytes = size_of_val(&table::LATIN)
            + size_of_val(&table::INDEX)
            + size_of_val(&table::KEYS)
            + size_of_val(&table::VALUES)
            + size_of_val(&table::START)
            + size_of_val(&table::POOL)
            + size_of_val(&table::FORMS)
            + size_of_val(&table::ASCII_INITIAL);
        println!(
            "fold table: {bytes} bytes ({} keys, {} expansions, {} mark forms)",
            table::KEYS.len(),
            table::START.len() - 1,
            table::FORMS.len()
        );
        assert!(bytes <= 48 * 1024, "{bytes} bytes");
    }

    /// The table reads as the lookup expects: keys sorted, each BMP block's
    /// keys where its index says, every value decodable.
    #[test]
    fn the_table_is_well_formed() {
        assert!(table::KEYS.windows(2).all(|w| w[0] < w[1]), "sorted keys");
        assert_eq!(table::KEYS.len(), table::VALUES.len());
        assert!(table::KEYS.first().is_none_or(|&k| k >= LATIN_END));
        for block in 0..BMP_BLOCKS {
            let (lo, hi) = (
                usize::from(table::INDEX[block]),
                usize::from(table::INDEX[block + 1]),
            );
            let range = (block as u32) << 6..((block as u32) + 1) << 6;
            assert!(
                table::KEYS[lo..hi].iter().all(|k| range.contains(k)),
                "block {block:#x}"
            );
        }
        let bmp = usize::from(table::INDEX[BMP_BLOCKS]);
        assert!(table::KEYS[..bmp].iter().all(|&k| k < 0x1_0000));
        assert!(table::KEYS[bmp..].iter().all(|&k| k >= 0x1_0000));
        let expansions = table::START.len() - 1;
        assert!(
            table::START.windows(2).all(|w| w[0] < w[1]),
            "no empty fold"
        );
        assert_eq!(usize::from(table::START[expansions]), table::POOL.len());
        // A value names an expansion that exists or a kind; a mark's forms
        // are folds, never a kind (`decode` reads them).
        for &v in table::LATIN.iter().chain(&table::VALUES) {
            let expansion = (EXPAND..KEEPS).contains(&v);
            assert!(!expansion || usize::from(v - EXPAND) < expansions, "{v:#x}");
        }
        for &(m, alone, kept) in &table::FORMS {
            for v in [alone, kept] {
                let expansion = (EXPAND..KEEPS).contains(&v);
                assert!(!(KEEPS..=0xdfff).contains(&v), "{m:?}: {v:#x}");
                assert!(
                    !expansion || usize::from(v - EXPAND) < expansions,
                    "{m:?}: {v:#x}"
                );
            }
        }
        assert!(table::FORMS.windows(2).all(|w| w[0].0 < w[1].0));
        // No Latin character but NUL folds to NUL (`after` reads NUL apart).
        assert!(table::LATIN[1..].iter().all(|&v| v != 0));
    }

    /// An ASCII character folds to itself in lower case: what the ASCII
    /// paths of `eq`, `cmp` and `Needle` assume.
    #[test]
    fn table_folds_ascii_to_lower_case() {
        for b in 1..0x80_u8 {
            let c = char::from(b);
            assert_eq!(
                table::LATIN[usize::from(b)],
                u16::from(b.to_ascii_lowercase()),
                "{c:?}"
            );
            let mut buf = [0; 4];
            let folded: Vec<char> = chars(c.encode_utf8(&mut buf)).collect();
            assert_eq!(folded, [c.to_ascii_lowercase()], "{c:?}");
        }
        assert_eq!(table::LATIN[0], KEEPS, "NUL keeps the marks after it");
    }

    /// What the parser's reject assumes of the first character of a text
    /// (`may_start_ascii`): every character folds to something there, never
    /// to a bidi mark unless it is one; a character whose fold there begins
    /// with ASCII is one `may_start_ascii` names, and it names no other.
    /// `ASCII_INITIAL`'s runs are sorted and apart.
    #[test]
    fn ascii_initial_names_every_fold_that_starts_with_ascii() {
        // The marks the parser's matcher skips.
        let bidi = crate::parse::is_bidi;
        let mut named = 0;
        for c in (0..=0x10_ffff).filter_map(char::from_u32) {
            let mut buf = [0; 4];
            let folded: Vec<char> = chars(c.encode_utf8(&mut buf)).collect();
            let first = *folded
                .first()
                .unwrap_or_else(|| panic!("{c:?} folds to nothing"));
            assert!(
                bidi(c) || !folded.iter().copied().any(bidi),
                "{c:?} folds to a bidi mark: {folded:?}"
            );
            assert_eq!(
                may_start_ascii(c),
                first.is_ascii(),
                "{c:?} folds to {folded:?}"
            );
            named += usize::from(first.is_ascii() && !c.is_ascii());
        }
        assert!(named > 500, "anchor: {named} non-ASCII characters do");
        let runs = &table::ASCII_INITIAL;
        assert!(runs.iter().all(|&(lo, hi)| LATIN_END <= lo && lo <= hi));
        assert!(
            runs.windows(2).all(|w| w[0].1 + 1 < w[1].0),
            "sorted, apart"
        );
    }

    /// Every Latin character but NUL folds to one character or an
    /// expansion, never a mark: what the Latin paths of `next` and
    /// `fold_one` assume.
    #[test]
    fn latin_values_are_folds() {
        for cp in 1..LATIN_END {
            let v = table::LATIN[cp as usize];
            assert!(v < KEEPS, "U+{cp:04X}: {v:#x}");
            assert!(v < EXPAND || cp >= 0x80, "U+{cp:04X}: ASCII folds to one");
        }
    }
}
