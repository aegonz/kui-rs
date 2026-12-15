//! Search folding (design note §3.9 and §9, tests 21 and 23): a query found
//! in text whatever its case, accents and width, as macOS's own folding
//! finds it, and texts ordered by their folds with the raw order breaking
//! ties.

use std::cmp::Ordering::{Equal, Greater, Less};

use kui_locale::fold::{self, Needle};

fn found(query: &str, text: &str) -> bool {
    Needle::new(query).expect("a short query").found_in(text)
}

fn folded(text: &str) -> String {
    fold::chars(text).collect()
}

/// Test 21: the design's cases, then the folds the generator showed on
/// macOS 27.2.0 (`fold_table`'s printout), then the marks' context.
#[test]
fn fold_matches() {
    for text in ["Café", "CAFÉ", "Cafe\u{301}", "un café noir", "CAFE"] {
        assert!(found("cafe", text), "{text:?}");
    }
    assert!(found("Café", "cafe"), "the query folds too");
    assert!(
        found("ＡＢＣ", "abc") && found("abc", "xＡＢＣx"),
        "fullwidth"
    );
    assert!(!found("cafe", "caffè latte") && !found("café", "cafard"));

    // `ß` and `ẞ` are `ss`, `ﬁ` is `fi`, `й` is `и`, `İ` is `i`, `ς` is `σ`,
    // the Ohm and Ångström signs are `ω` and `a`.
    assert!(found("strasse", "Straße") && found("STRASSE", "STRAẞE"));
    assert!(found("file", "ﬁle") && found("ffi", "ﬃ"));
    assert!(fold::eq("йод", "иод") && fold::eq("Ёлка", "елка"));
    assert!(fold::eq("İstanbul", "istanbul"));
    assert!(fold::eq("ΟΔΟΣ", "οδοσ") && fold::eq("ὁδός", "οδος"));
    assert!(fold::eq("\u{2126}", "ω") && fold::eq("\u{212b}", "a"));
    // The OS keeps these apart, and so does KUI: a dotless `ı` is no `i`, a
    // stroked `ł` no `l`, `ø`, `æ` and `œ` no `o`, `ae` or `oe`.
    assert!(!fold::eq("ı", "i") && !fold::eq("łódź", "lodz"));
    assert!(fold::eq("ŁÓDŹ", "łodz"));
    assert!(!fold::eq("ø", "o") && !fold::eq("æ", "ae") && !fold::eq("œ", "oe"));

    // Marks: dropped after a Latin, Greek or Cyrillic letter whatever they
    // are; part of the letter elsewhere (a Thai vowel sign, a Devanagari
    // vowel sign, the kana voiced mark); an accent dropped right after a
    // base that folds to itself (`€` and U+0301); a mark at the start
    // folds as a letter.
    assert_eq!(folded("a\u{301}\u{327}\u{3099}b"), "ab");
    assert!(!found("กน", "กิน") && found("กิน", "กินข้าว"));
    assert!(!found("कत", "कुत") && found("कु", "कुत"));
    assert!(!fold::eq("か\u{3099}", "か"));
    assert_eq!(folded("€\u{301}"), "€");
    assert_eq!(
        folded("€\u{3099}\u{301}"),
        "€\u{3099}\u{301}",
        "kept after a kept mark"
    );
    assert_eq!(folded("\u{301}e"), "\u{301}e");
    // After a dropped accent the next is kept; a mark read as a letter at
    // the start drops the accent after it.
    assert_eq!(folded("€\u{301}\u{301}"), "€\u{301}");
    assert_eq!(folded("\u{301}\u{301}"), "\u{301}");
    // One character past U+FFFF (Deseret) folds to one past it too.
    assert!(fold::eq("𐐀", "𐐨") && found("𐐨", "x𐐀y"));
    // The stated limit: kept marks in another order fold apart (Arabic
    // shadda and fatha as typed, and as normalized).
    assert!(!fold::eq("\u{628}\u{651}\u{64e}", "\u{628}\u{64e}\u{651}"));
    // A mark folded in context to its canonical parts (Tibetan U+0F73).
    assert_eq!(folded("\u{f40}\u{f73}"), "\u{f40}\u{f71}\u{f72}");
    // Bidi marks fold to themselves.
    assert_eq!(folded("A\u{200e}B"), "a\u{200e}b");
}

/// A needle holds 64 folded characters; an empty one is found everywhere.
#[test]
fn needle_limits() {
    let sixty_four = "ß".repeat(32);
    assert!(Needle::new(&sixty_four).is_some());
    assert!(Needle::new(&format!("{sixty_four}s")).is_none());
    assert!(Needle::new(&"x".repeat(Needle::MAX + 1)).is_none());
    let empty = Needle::new("").expect("empty");
    assert!(empty.is_empty() && empty.found_in("") && empty.found_in("abc"));
    let ss = Needle::new(&sixty_four).expect("64");
    assert!(ss.found_in(&"S".repeat(64)) && !ss.found_in(&"S".repeat(63)));
    assert!(!Needle::new("a").expect("a").found_in(""));
}

/// A tiny generator for the property tests.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[(self.next() % from.len() as u64) as usize]
    }

    fn text(&mut self, from: &[&str], most: u64) -> String {
        let n = self.next() % (most + 1);
        (0..n).map(|_| self.pick(from)).collect()
    }
}

/// Pieces that fold alike in different ways, and that repeat, so a search
/// meets partial matches, expansions and marks.
const PIECES: [&str; 16] = [
    "a", "A", "b", "s", "S", "ß", "ﬁ", "f", "i", "\u{301}", "é", "e", "Ａ", "ab", "ss", " ",
];

/// The needle's verdict equals a plain search over the folded characters:
/// self-overlapping queries, expansions and marks, ASCII and not.
#[test]
fn needle_agrees_with_a_plain_search() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut hits = 0;
    for _ in 0..20_000 {
        let query = rng.text(&PIECES, 4);
        let text = rng.text(&PIECES, 12);
        let q: Vec<char> = fold::chars(&query).collect();
        let t: Vec<char> = fold::chars(&text).collect();
        let plain = q.is_empty() || t.windows(q.len()).any(|w| w == q);
        let needle = Needle::new(&query).expect("short");
        assert_eq!(needle.found_in(&text), plain, "{query:?} in {text:?}");
        hits += usize::from(plain);
    }
    assert!(hits > 2_000 && hits < 18_000, "{hits} hits");
    // A query whose KMP fallback chains (`aabaa` falls back to `aa`, not
    // to nothing), on both paths.
    for (q, t) in [("aabaaaa", "aabaaabaaaa"), ("AABAAAA", "aabaaabäaaa")] {
        assert!(Needle::new(q).expect("q").found_in(t), "{q:?} in {t:?}");
    }
    // The ASCII path against the general one.
    for (q, t) in [
        ("abab", "abaabab"),
        ("aab", "aaab"),
        ("aaa", "aa"),
        ("BA", "xxab"),
    ] {
        let ascii = Needle::new(q).expect("q").found_in(t);
        let general = Needle::new(q).expect("q").found_in(&format!("{t}é"));
        assert_eq!(ascii, general, "{q:?} in {t:?}");
    }
}

/// Whether `text` holds `query`, by a plain search over the folded
/// characters.
fn plain_search(query: &str, text: &str) -> bool {
    let q: Vec<char> = fold::chars(query).collect();
    let t: Vec<char> = fold::chars(text).collect();
    t.windows(q.len()).any(|w| w == q)
}

/// The ASCII path, which skips eight bytes at a time to where a match may
/// start, agrees with a plain search over the folded characters, for random
/// queries and texts of letters in either case and of bytes one case bit
/// away from a query's first byte that is no letter (`1` and U+0011, a space
/// and NUL, `@` and a backtick, `[` and `{`, `_` and DEL), which never start
/// one.
#[test]
fn the_ascii_path_agrees_with_a_plain_search() {
    const BYTES: &[u8] = b"aAbBzZ1\x11 \x00@`[{_\x7f";
    let mut rng = Rng(0x5851_f42d_4c95_7f2d);
    let mut pick = |most: u64, least: u64| -> String {
        let n = least + rng.next() % (most - least + 1);
        (0..n)
            .map(|_| char::from(BYTES[(rng.next() % BYTES.len() as u64) as usize]))
            .collect()
    };
    let mut hits = 0;
    for _ in 0..50_000 {
        let query = pick(3, 1);
        let text = pick(40, 0);
        let found = plain_search(&query, &text);
        let needle = Needle::new(&query).expect("short");
        assert_eq!(needle.found_in(&text), found, "{query:?} in {text:?}");
        hits += usize::from(found);
    }
    assert!(hits > 5_000 && hits < 45_000, "anchor: {hits} hits");
}

/// The ASCII path finds a match that starts at every place of a 40-byte
/// text, across the words' edges, and none where the text holds only bytes
/// one case bit from the query's first (or a letter's neighbour): a text of
/// pairs of such a byte and `x`, then the same with the query's own first
/// byte and `x` at each place.
#[test]
fn the_ascii_path_finds_a_start_at_every_place() {
    for (query, start, near) in [
        ("wx", b'W', b'V'),
        ("wx", b'w', b'v'),
        ("1x", b'1', 0x11),
        (" x", b' ', 0),
        ("@x", b'@', b'`'),
        ("`x", b'`', b'@'),
        ("{x", b'{', b'['),
        ("[x", b'[', b'{'),
        ("\x7fx", 0x7f, b'_'),
        ("_x", b'_', 0x7f),
    ] {
        let pairs: Vec<u8> = [near, b'x'].repeat(20);
        let needle = Needle::new(query).expect("short");
        for at in (0..40).map(Some).chain([None]) {
            let mut text = pairs.clone();
            if let Some(at) = at {
                text[at] = start;
                if let Some(next) = text.get_mut(at + 1) {
                    *next = b'x';
                }
            }
            let text = String::from_utf8(text).expect("ASCII");
            // Found where the start has an `x` after it.
            let known = at.is_some_and(|at| at + 1 < 40);
            assert_eq!(plain_search(query, &text), known, "{query:?} in {text:?}");
            assert_eq!(needle.found_in(&text), known, "{query:?} in {text:?}");
        }
    }
}

/// Test 23: folded order, the raw order (code points) breaking ties.
#[test]
fn fold_cmp_orders() {
    assert_eq!(
        "Zebra".cmp("apple"),
        Less,
        "the raw order the fold corrects"
    );
    assert_eq!(fold::cmp("apple", "Zebra"), Less);
    assert_eq!(fold::cmp("Café", "cafe"), Less, "folded alike: C before c");
    assert_eq!(fold::cmp("cafe", "café"), Less, "folded alike: e before é");
    assert_eq!(fold::cmp("café", "cafe\u{301}"), Greater);
    assert_eq!(fold::cmp("Straße", "strasse"), Less);
    assert_eq!(fold::cmp("x", "x"), Equal);
    let mut column = ["zebra", "Äpfel", "apple", "Zoo", "école", "Eclair", "äpfel"];
    column.sort_by(|a, b| fold::cmp(a, b));
    assert_eq!(
        column,
        ["Äpfel", "äpfel", "apple", "Eclair", "école", "zebra", "Zoo"]
    );
}

/// `cmp` is a total order consistent with `eq` and with the folded
/// characters; only equal texts compare equal.
#[test]
fn fold_cmp_is_a_total_order() {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut ties = 0;
    let mut texts: Vec<String> = Vec::new();
    for _ in 0..20_000 {
        let a = rng.text(&PIECES, 5);
        // A third of the pairs a text and its upper case, folded alike.
        let b = if rng.next().is_multiple_of(3) {
            a.to_uppercase()
        } else {
            rng.text(&PIECES, 5)
        };
        let fa: Vec<char> = fold::chars(&a).collect();
        let fb: Vec<char> = fold::chars(&b).collect();
        let expect = fa.cmp(&fb).then_with(|| a.cmp(&b));
        assert_eq!(fold::cmp(&a, &b), expect, "{a:?} {b:?}");
        assert_eq!(fold::cmp(&b, &a), expect.reverse());
        assert_eq!(fold::eq(&a, &b), fa == fb, "{a:?} {b:?}");
        assert_eq!(fold::cmp(&a, &b) == Equal, a == b);
        ties += usize::from(fa == fb && a != b);
        texts.push(a);
    }
    assert!(ties > 2_000, "{ties} folded ties");
    texts.sort_by(|a, b| fold::cmp(a, b));
    assert!(texts.windows(2).all(|w| fold::cmp(&w[0], &w[1]) != Greater));
}
