//! The units a selection is made of: a character, a word, a paragraph.
//!
//! A double-click selects the word under the pointer and a triple-click its
//! paragraph; a drag from either then grows the selection by the same unit
//! ([`unit_at`], [`span_units`]). A word move goes to a word's edge
//! ([`EditUnit::Word`](kui_types::EditUnit::Word)).
//!
//! **Words** are UAX #29's word segments (`unicode-segmentation`): a run of
//! letters and digits with the marks inside it ("don't", "1,234.56"), a
//! run of spaces, a punctuation mark on its own, an emoji sequence, a flag.
//! A period, a colon or an underscore between letters stays inside the
//! word ("foo.bar", "a:b", "snake_case"); a hyphen or a slash does not.
//! A run of Katakana is one word; each Hiragana character and each CJK
//! ideograph is a word of its own: UAX #29 has no dictionary.
//!
//! **Every scan stays in its paragraph.** UAX #29 always breaks around a
//! line break (its rules WB3a and WB3b), so a scan from a paragraph's
//! start finds the bounds a scan from the text's start would, and a word
//! move or a double-click at the end of a long text reads its own
//! paragraph only. The one difference: U+001C to U+001E end a paragraph
//! here, but UAX #29 joins a mark after one to it; a scan breaks there, so
//! the mark starts the next paragraph's first word. A move that finds no
//! word in its paragraph goes on into the next one, as Option-Arrow does on
//! the Mac.
//!
//! **A scan segments one word.** Inside its paragraph a scan starts at the
//! last run of spaces before its position, not at the paragraph's start, so
//! a double-click or a word move at the end of a long line segments the
//! word there and its spaces; only the paragraph's bounds are found by a
//! plain search.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use super::{
    Selection, floor_char, next_grapheme, paragraph, paragraph_end, paragraph_start, prev_grapheme,
    snap_back,
};

/// What a press selects, by its click count: a character, a word, or a
/// paragraph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// A character as a reader sees one: an extended grapheme cluster.
    Char,
    /// A word segment: a word, a run of spaces, a punctuation mark.
    Word,
    /// A paragraph, without the break that ends it.
    Paragraph,
}

/// The `unit` that holds the character at byte `at`, inside its paragraph.
///
/// At the paragraph's end (its break, or the text's), the paragraph's last
/// unit, or nothing when it is empty. On grapheme boundaries: a word bound
/// inside a grapheme (a spacing mark, a prepended mark) grows outward.
///
/// A double-click passes the character under the pointer, not the caret
/// stop nearest it: a click on a word's last letter selects that word.
///
/// ```
/// use kui_text::edit::{Unit, unit_at};
///
/// let text = "don't stop\n1,234.56 here";
/// assert_eq!(&text[unit_at(text, 2, Unit::Word)], "don't");
/// assert_eq!(&text[unit_at(text, 5, Unit::Word)], " ");
/// assert_eq!(&text[unit_at(text, 13, Unit::Word)], "1,234.56");
/// assert_eq!(&text[unit_at(text, 10, Unit::Word)], "stop", "at the break");
/// assert_eq!(&text[unit_at(text, 13, Unit::Paragraph)], "1,234.56 here");
/// ```
pub fn unit_at(text: &str, at: usize, unit: Unit) -> Range<usize> {
    let at = snap_back(text, at);
    let held = paragraph(text, at);
    // The grapheme at `at`; at the paragraph's end, its last one (none in
    // an empty paragraph). A grapheme never crosses a paragraph's break:
    // each break is a control.
    let grapheme = if at < held.end {
        at..next_grapheme(text, at).unwrap_or(held.end)
    } else {
        prev_grapheme(text, at).map_or(held.start, |start| start.max(held.start))..at
    };
    match unit {
        Unit::Char => grapheme,
        Unit::Word => word_holding(text, held, grapheme),
        Unit::Paragraph => held,
    }
}

/// The selection a press's unit and the unit under the pointer make
/// together, as a drag after a double- or triple-click grows it.
///
/// For two units of one kind, which never partly overlap, it covers both
/// and is anchored at the press's unit's far end from the pointer, so the
/// press's whole unit stays selected whichever way the drag goes.
///
/// ```
/// use kui_text::edit::{Selection, span_units};
///
/// // "one two three": pressed on "two", dragged onto "three", then "one".
/// assert_eq!(span_units(4..7, 8..13), Selection { anchor: 4, head: 13 });
/// assert_eq!(span_units(4..7, 0..3), Selection { anchor: 7, head: 0 });
/// assert_eq!(span_units(4..7, 4..7), Selection { anchor: 4, head: 7 });
/// ```
pub fn span_units(anchor: Range<usize>, under: Range<usize>) -> Selection {
    if under.start < anchor.start {
        Selection {
            anchor: anchor.end,
            head: under.start,
        }
    } else {
        Selection {
            anchor: anchor.start,
            head: under.end.max(anchor.end),
        }
    }
}

/// The word segment of paragraph `held` that holds `grapheme`'s last
/// scalar, on grapheme boundaries; nothing for no grapheme (an empty
/// paragraph).
///
/// A word bound inside a grapheme (a spacing mark with no word class, as
/// U+0E33 or U+0EB3 after a letter of another script) gives the grapheme
/// to the segment its last scalar is in: both ends snap back, so the words
/// of a paragraph never overlap, and each grapheme is in one.
fn word_holding(text: &str, held: Range<usize>, grapheme: Range<usize>) -> Range<usize> {
    if grapheme.is_empty() {
        return grapheme;
    }
    let last = floor_char(text, grapheme.end - 1);
    let from = scan_start(text, held.start, last);
    let (start, segment) = text[from..held.end]
        .split_word_bound_indices()
        .map(|(index, segment)| (from + index, segment))
        .find(|&(start, segment)| last < start + segment.len())
        .unwrap_or((grapheme.start, &text[grapheme.clone()]));
    snap_back(text, start)..snap_back(text, start + segment.len())
}

/// Where a scan for the word bounds at and after `at` may start, in the
/// paragraph from `start`: the start of the last run of spaces before
/// `at`, else `start`.
///
/// UAX #29 breaks before a space that follows anything but a space (only
/// its rule WB3d joins a space to what comes before it, another space),
/// and none of its rules looks back past a space, so a scan from there
/// finds the bounds a scan from the paragraph's start would.
fn scan_start(text: &str, start: usize, at: usize) -> usize {
    let Some(space) = text[start..at].rfind(is_space) else {
        return start;
    };
    let mut run = start + space;
    while let Some(c) = text[start..run]
        .chars()
        .next_back()
        .filter(|&c| is_space(c))
    {
        run -= c.len_utf8();
    }
    run
}

/// A space UAX #29 joins to the next one: its word class WSegSpace.
const fn is_space(c: char) -> bool {
    matches!(
        c,
        ' ' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200A}' | '\u{205F}' | '\u{3000}'
    )
}

/// A word, for a word move: a segment with a letter or a digit. Spaces and
/// punctuation are skipped on the way, as Option-Arrow does on macOS;
/// UAX #29's bounds alone would stop at each.
fn is_word(segment: &str) -> bool {
    segment.chars().any(char::is_alphanumeric)
}

/// The start of the word before `at`, or of the word `at` is inside: in
/// `at`'s paragraph, else in the nearest paragraph before it with a word;
/// `0` when there is none. `at` is on a scalar boundary, at most the
/// text's length.
pub(super) fn word_start_before(text: &str, at: usize) -> usize {
    let mut before = at;
    let mut start = paragraph_start(text, before);
    loop {
        let from = scan_start(text, start, before);
        let found = text[from..]
            .split_word_bound_indices()
            .map(|(index, segment)| (from + index, segment))
            .take_while(|&(index, _)| index < before)
            .filter(|&(_, segment)| is_word(segment))
            .last();
        if let Some((index, _)) = found {
            return index;
        }
        if from > start {
            // No word from that run of spaces on: the word before it.
            before = from;
            continue;
        }
        // The break that ends the paragraph before, then that paragraph.
        match text[..start].chars().next_back() {
            Some(c) => {
                before = start - c.len_utf8();
                start = paragraph_start(text, before);
            }
            None => return 0,
        }
    }
}

/// The end of the word after `at`, or of the word `at` is inside: in
/// `at`'s paragraph, else in the nearest paragraph after it with a word;
/// the text's end when there is none. `at` is on a scalar boundary, at
/// most the text's length.
pub(super) fn word_end_after(text: &str, at: usize) -> usize {
    let mut from = at;
    loop {
        let (start, end) = (paragraph_start(text, from), paragraph_end(text, from));
        let scan = scan_start(text, start, at.clamp(start, end));
        let found = text[scan..end]
            .split_word_bound_indices()
            .map(|(index, segment)| (scan + index + segment.len(), segment))
            .find(|&(stop, segment)| stop > at && is_word(segment));
        if let Some((stop, _)) = found {
            return stop;
        }
        // Past the break that ends this paragraph, into the next.
        match text[end..].chars().next() {
            Some(c) => from = end + c.len_utf8(),
            None => return text.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{Edit, EditBuffer, PlainLine, is_grapheme_boundary};
    use kui_types::{EditDirection, EditUnit};

    const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    const FLAG: &str = "\u{1F1FA}\u{1F1F8}";

    /// The text of the `unit` at the first byte of `probe`'s first match
    /// in `text`, at an offset `skip` bytes in.
    fn at<'t>(text: &'t str, probe: &str, skip: usize, unit: Unit) -> &'t str {
        let found = text.find(probe).expect("the probe is in the text");
        &text[unit_at(text, found + skip, unit)]
    }

    /// A double-click's word: a run of spaces is one, a punctuation mark
    /// its own, an apostrophe and a number's separators stay inside, an
    /// emoji sequence and a flag are one each, and each ideograph is one.
    #[test]
    fn a_word_is_a_uax_29_segment() {
        let text = format!("don't  stop, 1,234.56 {FAMILY}{FLAG} \u{65E5}\u{672C}\u{8A9E}");
        let word = |probe: &str, skip| at(&text, probe, skip, Unit::Word);
        assert_eq!(word("don't", 0), "don't");
        assert_eq!(word("don't", 3), "don't", "the apostrophe");
        assert_eq!(word("  ", 1), "  ", "a run of spaces");
        assert_eq!(word(",", 0), ",", "a punctuation mark");
        assert_eq!(word("1,234", 2), "1,234.56", "a number's separators");
        assert_eq!(word(FAMILY, 4), FAMILY, "a joined family");
        assert_eq!(word(FLAG, 0), FLAG, "a flag");
        assert_eq!(word("\u{672C}", 0), "\u{672C}", "one ideograph");
        assert_eq!(word("\u{8A9E}", 0), "\u{8A9E}");

        let text = "foo.bar a:b snake_case a-b \u{3072}\u{3089} \u{30AB}\u{30BF}\u{30AB}\u{30CA}";
        let word = |probe: &str, skip| at(text, probe, skip, Unit::Word);
        assert_eq!(word("foo.bar", 4), "foo.bar", "a period between letters");
        assert_eq!(word("a:b", 1), "a:b", "a colon between letters");
        assert_eq!(word("snake_case", 5), "snake_case", "an underscore");
        assert_eq!(word("a-b", 1), "-", "a hyphen is its own");
        assert_eq!(word("a-b", 0), "a");
        assert_eq!(word("\u{3089}", 0), "\u{3089}", "a Hiragana character");
        assert_eq!(
            word("\u{30AB}", 3),
            "\u{30AB}\u{30BF}\u{30AB}\u{30CA}",
            "a Katakana run"
        );
    }

    /// The paragraph's end (its break, or the text's) gives its last unit;
    /// an empty paragraph gives nothing; a unit never takes the break.
    #[test]
    fn a_paragraphs_end_gives_its_last_unit() {
        let text = "ab cd\r\n\nef";
        for (unit, want) in [
            (Unit::Char, 4..5),
            (Unit::Word, 3..5),
            (Unit::Paragraph, 0..5),
        ] {
            assert_eq!(unit_at(text, 5, unit), want, "{unit:?} at the CRLF");
            assert_eq!(unit_at(text, 6, unit), want, "{unit:?} inside the CRLF");
            assert_eq!(unit_at(text, 7, unit), 7..7, "{unit:?} on an empty line");
        }
        assert_eq!(unit_at(text, 10, Unit::Word), 8..10, "at the text's end");
        assert_eq!(unit_at(text, 99, Unit::Char), 9..10, "past it");
        assert_eq!(unit_at("", 0, Unit::Word), 0..0);
        assert_eq!(unit_at(text, 0, Unit::Char), 0..1);
    }

    /// A word bound inside a grapheme gives the grapheme to the word its
    /// last scalar is in, and a position inside a scalar or a grapheme
    /// counts as that grapheme.
    #[test]
    fn a_unit_sits_on_grapheme_boundaries() {
        let text = "a\u{E33} \u{600}b e\u{301}x";
        assert_eq!(unit_at(text, 0, Unit::Word), 0..4, "a spacing mark");
        assert_eq!(unit_at(text, 7, Unit::Word), 5..8, "a number sign");
        assert_eq!(unit_at(text, 5, Unit::Word), 5..8, "the sign's own press");
        // U+0E33 has no word class: "b" and it are one grapheme, cut by the
        // bound after "ab", and the grapheme goes with its last scalar.
        let cut = "ab\u{E33}";
        assert_eq!(unit_at(cut, 1, Unit::Word), 1..5, "the cut grapheme");
        assert_eq!(unit_at(cut, 0, Unit::Word), 0..1, "the word before it");
        assert_eq!(unit_at(text, 10, Unit::Char), 9..12, "inside a scalar");
        assert_eq!(unit_at(text, 9, Unit::Word), 9..13);
    }

    /// The drag after a double-click covers the press's word and the one
    /// under the pointer, anchored at the press's far end either way.
    #[test]
    fn span_units_anchors_at_the_far_end() {
        let text = "one two three";
        let two = unit_at(text, 5, Unit::Word);
        let span = |probe: usize| span_units(two.clone(), unit_at(text, probe, Unit::Word));
        assert_eq!(
            span(9),
            Selection {
                anchor: 4,
                head: 13
            }
        );
        assert_eq!(span(7), Selection { anchor: 4, head: 8 }, "the space");
        assert_eq!(span(5), Selection { anchor: 4, head: 7 }, "the same word");
        assert_eq!(span(1), Selection { anchor: 7, head: 0 });
        assert_eq!(span(3), Selection { anchor: 7, head: 3 }, "the space");
        assert_eq!(
            span_units(0..13, 4..7),
            Selection {
                anchor: 0,
                head: 13
            },
            "a smaller unit inside the press's keeps it whole"
        );
    }

    /// A word move goes on into the next paragraph when its own has no
    /// word left, over empty lines and lines of spaces.
    #[test]
    fn a_word_move_crosses_paragraphs() {
        let text = "one two\n\n  \r\nthree, \u{2029}";
        assert_eq!(word_start_before(text, 13), 4, "from a line's start");
        assert_eq!(word_start_before(text, 18), 13);
        assert_eq!(word_start_before(text, 6), 4, "inside a word");
        assert_eq!(word_start_before(text, 3), 0);
        assert_eq!(word_end_after(text, 7), 18, "from a line's end");
        assert_eq!(word_end_after(text, 18), text.len(), "none after");
        assert_eq!(word_end_after(text, 0), 3);
        assert_eq!(word_start_before("  ", 2), 0, "none before");
        // UAX #29 joins the mark to U+001C; the scan breaks between them.
        let text = "a\u{1C}\u{5B0}";
        assert_eq!(word_start_before(text, 4), 2, "the mark starts a word");
        assert_eq!(word_start_before(text, 2), 0);
        assert_eq!(word_end_after(text, 0), 1);
        assert_eq!(word_end_after(text, 1), 4);
    }

    /// Pieces that make word and grapheme bounds hard, and every paragraph
    /// break the buffer knows.
    const PIECES: &[&str] = &[
        "a",
        "word",
        "don't",
        "1,234.56",
        " ",
        "  ",
        ",",
        ".",
        "'",
        "\u{301}",
        "\u{200D}",
        "\u{E33}",
        "\u{600}",
        "\u{65E5}",
        FAMILY,
        FLAG,
        "\u{1F1EB}",
        "\r\n",
        "\r",
        "\n",
        "\u{2029}",
        "\u{85}",
        "\u{B}",
        "\u{1C}",
        "\u{1E}",
        "\u{5B0}",
        "\u{3000}",
        "\u{2007}",
        " \u{301}",
        "x\u{308}",
        "\u{1F600}",
    ];

    /// The whole text's word segments, a paragraph break UAX #29 joins
    /// marks to (U+001C to U+001E) split from them, as a scan in
    /// paragraphs splits it.
    fn whole_segments(text: &str) -> Vec<(usize, &str)> {
        let mut segments = Vec::new();
        for (index, segment) in text.split_word_bound_indices() {
            match segment.chars().next() {
                Some(c @ '\u{1C}'..='\u{1E}') if segment.len() > 1 => {
                    let n = c.len_utf8();
                    segments.push((index, &segment[..n]));
                    let rest = segment[n..].split_word_bound_indices();
                    segments.extend(rest.map(|(at, piece)| (index + n + at, piece)));
                }
                _ => segments.push((index, segment)),
            }
        }
        segments
    }

    /// The bounded scans against the whole-text scans they replace, at
    /// every position of random texts; and the words a press selects
    /// never overlap: a press anywhere in one selects that one.
    #[test]
    fn bounded_scans_match_whole_text_scans() {
        fn whole_start(text: &str, at: usize) -> usize {
            let mut start = 0;
            for (index, segment) in whole_segments(text) {
                if index >= at {
                    break;
                }
                if is_word(segment) {
                    start = index;
                }
            }
            start
        }
        fn whole_end(text: &str, at: usize) -> usize {
            whole_segments(text)
                .into_iter()
                .map(|(index, segment)| (index + segment.len(), segment))
                .find(|&(end, segment)| end > at && is_word(segment))
                .map_or(text.len(), |(end, _)| end)
        }
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for round in 0..2_000 {
            let text: String = (0..next(12)).map(|_| PIECES[next(PIECES.len())]).collect();
            for at in (0..=text.len()).filter(|&at| text.is_char_boundary(at)) {
                let context = format!("round {round}: {text:?} at {at}");
                assert_eq!(
                    word_start_before(&text, at),
                    whole_start(&text, at),
                    "{context}"
                );
                assert_eq!(word_end_after(&text, at), whole_end(&text, at), "{context}");
                let word = unit_at(&text, at, Unit::Word);
                assert!(
                    word.start <= word.end && word.end <= text.len(),
                    "{context}"
                );
                let held = paragraph(&text, snap_back(&text, at));
                assert!(
                    held.start <= word.start && word.end <= held.end,
                    "{context}: {word:?} outside {held:?}"
                );
                let starts = word.clone().filter(|&p| text.is_char_boundary(p));
                for press in starts.filter(|&p| is_grapheme_boundary(&text, p)) {
                    assert_eq!(
                        unit_at(&text, press, Unit::Word),
                        word,
                        "{context}: pressed at {press}"
                    );
                }
            }
        }
    }

    /// Option-Left and Option-Backspace at the end of a 1 MB text of
    /// 20,000 lines, Option-Right at the start of its last line, and a
    /// double- and a triple-click on its last word read that line only:
    /// each retires about as many instructions as the same on the first
    /// line (F-322). The least of 5 rounds, each move on its own copy.
    #[cfg(target_os = "macos")]
    #[test]
    fn word_scans_at_the_end_of_a_long_text_read_one_paragraph() {
        use kui_counters::cpu::CpuReading;

        let line = "the quick brown fox jumps over the lazy dog, twice\n";
        let text = line.repeat(20_000);
        assert!(text.len() >= 1_000_000);
        let last_line = text.len() - line.len();
        // From `caret`, the instructions `step` retires, and where the
        // caret lands.
        let cost = |caret: usize, step: Edit<'static>| {
            let mut buffer = EditBuffer::with_text(&text, false);
            let _ = buffer.apply(
                Edit::SetSelection {
                    anchor: caret,
                    head: caret,
                },
                &PlainLine,
            );
            (0..5)
                .map(|_| {
                    let mut copy = buffer.clone();
                    let before = CpuReading::start();
                    let _ = std::hint::black_box(copy.apply(step, &PlainLine));
                    let spent = CpuReading::end().since(before).thread_instructions;
                    (spent, copy.selection().head)
                })
                .min()
                .expect("a round")
        };
        let unit = EditUnit::Word;
        let mover = |dir| Edit::Move {
            dir,
            unit,
            extend: false,
        };
        let rub = Edit::Delete {
            dir: EditDirection::Backward,
            unit,
        };
        let end = line.len() - 1;
        for (name, step, from, lands) in [
            ("Option-Left", mover(EditDirection::Left), end, 45),
            ("Option-Backspace", rub, end, 45),
            ("Option-Right", mover(EditDirection::Right), 0, 3),
        ] {
            let (first, to) = cost(from, step);
            assert_eq!(to, lands, "{name} on the first line");
            let (last, to) = cost(last_line + from, step);
            assert_eq!(to, last_line + lands, "{name} on the last line");
            assert!(
                last < 2 * first + 20_000,
                "{name} on the last line retired {last} instructions, on the first {first}"
            );
        }
        // A press on "twice": the instructions it retires, and its unit.
        let press = |at: usize, unit: Unit| {
            (0..5)
                .map(|_| {
                    let before = CpuReading::start();
                    let held = std::hint::black_box(unit_at(std::hint::black_box(&text), at, unit));
                    (CpuReading::end().since(before).thread_instructions, held)
                })
                .min_by_key(|&(spent, _)| spent)
                .expect("a round")
        };
        for (unit, want) in [(Unit::Word, 45..50), (Unit::Paragraph, 0..50)] {
            let (first, held) = press(end - 2, unit);
            assert_eq!(held, want, "{unit:?} on the first line");
            let (last, held) = press(last_line + end - 2, unit);
            assert_eq!(
                held,
                last_line + want.start..last_line + want.end,
                "{unit:?} on the last line"
            );
            assert!(
                last < 2 * first + 20_000,
                "a {unit:?} press on the last line retired {last} instructions, on the first {first}"
            );
        }
    }

    /// On one 20 KB line, a double-click and Option-Left at its end, and
    /// Option-Right from its last word, segment that word and its spaces,
    /// not the line up to them: each retires about what finding the line's
    /// bounds does. The least of 5 rounds.
    #[cfg(target_os = "macos")]
    #[test]
    fn word_scans_on_a_long_line_segment_one_word() {
        use kui_counters::cpu::CpuReading;

        let line = "the quick brown fox jumps over the lazy dog, twice ".repeat(400);
        assert!(line.len() >= 20_000);
        let least = |run: &dyn Fn() -> usize| {
            (0..5)
                .map(|_| {
                    let before = CpuReading::start();
                    let got = std::hint::black_box(run());
                    (CpuReading::end().since(before).thread_instructions, got)
                })
                .min()
                .expect("a round")
        };
        // "twice" and the space after it end the line.
        let twice = line.len() - 6;
        let (bounds, end) = least(&|| unit_at(&line, twice + 3, Unit::Paragraph).end);
        assert_eq!(end, line.len());
        let (press, start) = least(&|| unit_at(&line, twice + 3, Unit::Word).start);
        assert_eq!(start, twice);
        let (left, to) = least(&|| word_start_before(&line, line.len()));
        assert_eq!(to, twice);
        let (right, to) = least(&|| word_end_after(&line, twice));
        assert_eq!(to, twice + 5);
        for (name, spent) in [
            ("a double-click", press),
            ("Option-Left", left),
            ("Option-Right", right),
        ] {
            assert!(
                spent < 2 * bounds + 20_000,
                "{name} at the end of a 20 KB line retired {spent} instructions; its bounds {bounds}"
            );
        }
    }
}
