//! F-788: the vendored cosmic-text (`vendor/cosmic-text/KUI-PATCH.md`) skips
//! `unicode_bidi::BidiInfo` when `cosmic_text::bidi_ltr_only` says a line is
//! one left-to-right paragraph at level 0, and shapes it as one span.
//!
//! The skip is sound only if BidiInfo itself would find exactly that, so the
//! first test runs BidiInfo over every Unicode scalar value the check lets
//! through, alone and among letters, figures, spaces and punctuation, and asks
//! for one left-to-right paragraph over the whole text with every level 0. The
//! others hold the shaped line's spans to what the bidi path gave, and the
//! check to the text it must keep cheap (no false refusals on common scripts).

use cosmic_text::{Attrs, AttrsList, FontSystem, ShapeLine, Shaping, bidi_ltr_only};
use unicode_bidi::{BidiInfo, Level};

/// One left-to-right paragraph over all of `text`, every level 0, as BidiInfo
/// computes it; `None` when so, else what differs.
fn bidi_differs(text: &str) -> Option<String> {
    let bidi = BidiInfo::new(text, None);
    if text.is_empty() {
        return (!bidi.paragraphs.is_empty()).then(|| "a paragraph in empty text".to_owned());
    }
    if bidi.paragraphs.len() != 1 {
        return Some(format!("{} paragraphs", bidi.paragraphs.len()));
    }
    let paragraph = &bidi.paragraphs[0];
    if paragraph.range != (0..text.len()) || paragraph.level != Level::ltr() {
        return Some(format!(
            "paragraph {:?} at {:?}",
            paragraph.range, paragraph.level
        ));
    }
    // The resolved levels before the line rules (L1), so stricter than the
    // levels cosmic-text's spans take.
    (bidi.levels.iter())
        .position(|level| *level != Level::ltr())
        .map(|at| format!("level {:?} at byte {at}", bidi.levels[at]))
}

#[test]
fn every_character_the_check_passes_is_level_0_in_one_ltr_paragraph() {
    let mut passed = 0_u32;
    let mut failures = Vec::new();
    for c in (0..=0x10_FFFF_u32).filter_map(char::from_u32) {
        let alone = c.to_string();
        if !bidi_ltr_only(&alone) {
            continue;
        }
        passed += 1;
        // Alone, after a letter, before and after figures and a decimal
        // point, beside spaces and punctuation, and doubled.
        let among = format!("{c}a{c}1{c} 2.5{c}{c} ({c}) 3{c}%");
        assert!(
            bidi_ltr_only(&among),
            "U+{:04X}: the check refuses {among:?}",
            u32::from(c)
        );
        for text in [alone.as_str(), among.as_str()] {
            if let Some(why) = bidi_differs(text) {
                failures.push(format!("U+{:04X} in {text:?}: {why}", u32::from(c)));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} texts the check passes are not one LTR paragraph at level 0, first: {:?}",
        failures.len(),
        &failures[..failures.len().min(8)]
    );
    // Nearly all of Unicode is left-to-right; the count guards a check that
    // passes nothing.
    assert!(
        passed > 1_000_000,
        "the check passed only {passed} characters"
    );
}

/// One character of each bidi class the check passes: L, EN, ES, ET, CS,
/// NSM, BN, S, WS and ON (two of ON: an ASCII bracket and a dash).
const PASSED_CLASSES: [char; 11] = [
    'a', '1', '+', '%', ',', '\u{301}', '\u{200B}', '\t', ' ', '(', '\u{2014}',
];

/// The exhaustive test reads each character alone or beside a fixed
/// context; this one runs every sequence of up to four passed classes, so
/// rules that read neighbours (W1-W7, N1-N2, X9's removed characters) see
/// every ordering.
#[test]
fn every_sequence_of_passed_classes_is_level_0_in_one_ltr_paragraph() {
    let mut texts = vec![String::new()];
    let mut checked = 0_u32;
    for _ in 0..4 {
        let mut longer = Vec::with_capacity(texts.len() * PASSED_CLASSES.len());
        for text in &texts {
            for c in PASSED_CLASSES {
                let mut next = text.clone();
                next.push(c);
                assert!(bidi_ltr_only(&next), "the check refuses {next:?}");
                assert_eq!(bidi_differs(&next), None, "{next:?}");
                checked += 1;
                longer.push(next);
            }
        }
        texts = longer;
    }
    assert_eq!(checked, 11 + 121 + 1_331 + 14_641);
}

#[test]
fn the_check_refuses_right_to_left_explicit_and_separator_characters() {
    for (text, why) in [
        ("abc \u{5D0}", "Hebrew letter, R"),
        ("abc \u{628}", "Arabic letter, AL"),
        (
            "abc \u{661}\u{662}",
            "Arabic-Indic digits, AN (raised two levels)",
        ),
        ("a\u{200F}b", "right-to-left mark, R"),
        ("a\u{202A}b\u{202C}", "LRE ... PDF (raised to level 2)"),
        ("a\u{202D}b\u{202C}", "LRO ... PDF"),
        ("a\u{2066}b\u{2069}", "LRI ... PDI"),
        ("a\u{2068}b\u{2069}", "FSI ... PDI"),
        ("a\u{2029}b", "paragraph separator, B"),
        ("a\u{85}b", "next line, B"),
        ("a\nb", "line feed, B"),
        ("a\rb", "carriage return, B"),
        ("a\u{1C}b", "file separator, B"),
    ] {
        assert!(
            !bidi_ltr_only(text),
            "{why}: {text:?} must take the bidi path"
        );
    }
}

#[test]
fn the_check_passes_common_left_to_right_text() {
    for text in [
        "",
        "TEMP 187.42 +1.3%\t(est.)",
        "Ünïcödé façade — naïve “quotes” … 12:30",
        "日本語のテキスト、中文文本",
        "हिन्दी पाठ और ภาษาไทย",
        "Ελληνικά Кириллица",
        "emoji 👍🏽 🇨🇦 ✨ e\u{301}",
        "zero\u{200B}width\u{200D}joiner\u{FE0F}",
        "a\u{200E}b",
    ] {
        assert!(bidi_ltr_only(text), "{text:?} should skip BidiInfo");
        assert_eq!(bidi_differs(text), None, "{text:?}");
    }
}

/// A font system over the bundled Tuffy face alone (a character it lacks
/// shapes as its missing glyph, which still carries its text range).
fn fonts() -> FontSystem {
    let mut db = cosmic_text::fontdb::Database::new();
    db.load_font_data(include_bytes!("../fonts/Tuffy.ttf").to_vec());
    FontSystem::new_with_locale_and_db("en-US".into(), db)
}

fn shape(fonts: &mut FontSystem, text: &str) -> ShapeLine {
    ShapeLine::new(
        fonts,
        text,
        &AttrsList::new(&Attrs::new()),
        Shaping::Advanced,
        8,
    )
}

/// Each span's byte range (first glyph's start to last glyph's end), level
/// and glyph count, in order.
fn spans(line: &ShapeLine) -> Vec<(usize, usize, u8, usize)> {
    line.spans
        .iter()
        .map(|span| {
            let glyphs: Vec<_> = span.words.iter().flat_map(|word| &word.glyphs).collect();
            let start = glyphs.iter().map(|glyph| glyph.start).min().unwrap_or(0);
            let end = glyphs.iter().map(|glyph| glyph.end).max().unwrap_or(0);
            (start, end, span.level.number(), glyphs.len())
        })
        .collect()
}

#[test]
fn a_left_to_right_line_is_one_level_0_span_and_an_empty_line_none() {
    let mut fonts = fonts();
    let empty = shape(&mut fonts, "");
    assert!(
        empty.spans.is_empty() && !empty.rtl,
        "an empty line has no span"
    );
    for text in ["hello world", "a\tb 12.5%", "e\u{301} 日本"] {
        let line = shape(&mut fonts, text);
        assert!(!line.rtl, "{text:?}");
        let got = spans(&line);
        assert_eq!(got.len(), 1, "{text:?}: {got:?}");
        assert_eq!(
            (got[0].0, got[0].1, got[0].2),
            (0, text.len(), 0),
            "{text:?}"
        );
    }
}

#[test]
fn lines_the_check_refuses_keep_the_bidi_paths_spans() {
    let mut fonts = fonts();
    // Figures of class AN sit two levels up: three spans.
    let mixed = shape(&mut fonts, "ab \u{661}\u{662} cd");
    let levels: Vec<u8> = spans(&mixed).iter().map(|span| span.2).collect();
    assert_eq!(levels, [0, 2, 0], "{:?}", spans(&mixed));
    assert!(!mixed.rtl);
    // An embedding: the embedded letter at level 2.
    let embedded = shape(&mut fonts, "a\u{202A}b\u{202C}c");
    assert!(
        spans(&embedded).iter().any(|span| span.2 == 2),
        "{:?}",
        spans(&embedded)
    );
    // A right-to-left line.
    let hebrew = shape(&mut fonts, "\u{5D0}\u{5D1} 12");
    assert!(hebrew.rtl);
    // Two left-to-right paragraphs in one line: one span each.
    let two = shape(&mut fonts, "a\u{2029}b");
    assert_eq!(two.spans.len(), 2, "{:?}", spans(&two));
}
