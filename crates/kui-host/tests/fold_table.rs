//! Test 22 (design note §9): kui-locale's fold table against the OS's own
//! folding (`CFStringFold`, case, diacritic and width insensitive, no
//! locale) over every code point, alone and in context.
//!
//! On the OS version the table was generated on ([`fold::GENERATED_ON`])
//! every case must agree. On another version a few differences are the
//! OS's drift (a new Unicode version moves tens of characters): the test
//! prints them and passes up to [`DRIFT`], and `cargo run -p kui-host
//! --example fold_table` regenerates the table; past it the fold is broken
//! (a wrong rule moves thousands).
//!
//! The fold's stated limit is judged apart: where the OS puts several kept
//! marks in canonical order and KUI keeps the written order, the two folds
//! must hold the same characters.

#![cfg(target_os = "macos")]

use kui_host::app::locale_source::{os_fold, os_version};
use kui_locale::fold;

/// The most differences another OS version may show before the test fails.
const DRIFT: usize = 64;

fn kui(text: &str) -> String {
    fold::chars(text).collect()
}

/// The same characters in any order.
fn same_marks(ours: &str, theirs: &str) -> bool {
    let sorted = |text: &str| {
        let mut chars: Vec<char> = text.chars().collect();
        chars.sort_unstable();
        chars
    };
    sorted(ours) == sorted(theirs)
}

/// The cases that disagree, a few of them kept to show.
#[derive(Default)]
struct Misses {
    count: usize,
    shown: Vec<String>,
}

impl Misses {
    fn check(&mut self, text: &str) {
        self.check_by(text, |ours, theirs| ours == theirs);
    }

    fn check_by(&mut self, text: &str, same: impl Fn(&str, &str) -> bool) {
        let (ours, theirs) = (kui(text), os_fold(text));
        if !same(&ours, &theirs) {
            self.count += 1;
            if self.shown.len() < 12 {
                self.shown.push(format!(
                    "{} -> KUI {} OS {}",
                    codes(text),
                    codes(&ours),
                    codes(&theirs)
                ));
            }
        }
    }
}

fn codes(text: &str) -> String {
    let codes: Vec<String> = text.chars().map(|c| format!("{:04X}", c as u32)).collect();
    format!("[{}]", codes.join(" "))
}

/// A tiny generator for the random texts.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn fold_table_matches_os() {
    let scalars: Vec<char> = (0..=0x10_ffff).filter_map(char::from_u32).collect();
    let mut cases: Vec<(&str, Misses)> = Vec::new();

    // Every code point alone.
    let mut alone = Misses::default();
    for &c in &scalars {
        alone.check(&c.to_string());
    }
    cases.push(("alone", alone));

    // Every code point after a Latin letter, after a base that folds to
    // itself, and after one that keeps its marks: the marks, the accents
    // among them and each mark's kept form.
    let mut marks = Vec::new();
    for base in ['a', '€', 'Ա'] {
        let mut after = Misses::default();
        for &c in &scalars {
            let text = format!("{base}{c}");
            after.check(&text);
            if base == 'a' && os_fold(&text) == "a" {
                marks.push(c);
            }
        }
        cases.push((
            match base {
                'a' => "after a",
                '€' => "after €",
                _ => "after Ա",
            },
            after,
        ));
    }
    assert!(marks.len() > 1000, "{} marks", marks.len());
    let is_mark = |c: char| marks.binary_search(&c).is_ok();
    // The accents: also dropped right after a base that folds to itself.
    let accents: Vec<char> = marks
        .iter()
        .copied()
        .filter(|&m| os_fold(&format!("€{m}")) == "€")
        .collect();
    assert!(accents.len() > 100, "{} accents", accents.len());

    // Every base's effect on a mark after it.
    let mut bases = Misses::default();
    for &b in scalars.iter().filter(|&&b| !is_mark(b)) {
        bases.check(&format!("{b}\u{301}"));
        bases.check(&format!("{b}\u{3099}"));
    }
    cases.push(("base and mark", bases));

    let context = marks_in_context(&marks, &accents);
    cases.push(("mark in context", context));

    let (random, limit) = random_texts(&scalars, &marks);
    cases.push(("random", random));
    cases.push(("marks in another order", limit));

    let os = os_version();
    let exact = os == fold::GENERATED_ON;
    println!(
        "fold table generated on {}, checked on {os}",
        fold::GENERATED_ON
    );
    let mut total = 0;
    for (name, misses) in &cases {
        println!("{name}: {} differ", misses.count);
        for shown in &misses.shown {
            println!("  {shown}");
        }
        total += misses.count;
    }
    if exact {
        assert_eq!(
            total, 0,
            "the table disagrees with the OS it was generated on"
        );
    } else if total > 0 {
        println!("{total} differences: the OS's folding drifted; regenerate the table");
        assert!(total <= DRIFT, "{total} differences: more than drift");
    }
}

/// Every mark after representative bases, alone and before a letter;
/// every accent twice after them, together and apart (the state after a
/// dropped accent); every mark at the start, before an accent and a letter
/// (the state after a mark read as a letter).
fn marks_in_context(marks: &[char], accents: &[char]) -> Misses {
    let mut context = Misses::default();
    for b in [
        'a', 'Z', 'é', 'ß', 'Ω', 'ж', 'Ａ', 'ﬁ', '1', ' ', '€', 'ա', 'Ա', 'ก', 'क', 'ب', '가',
        'か', 'Ⱥ', '\u{ff00}',
    ] {
        for &m in marks {
            context.check(&format!("{b}{m}"));
            context.check(&format!("{b}{m}x"));
        }
        for &a in accents {
            context.check(&format!("{b}{a}{a}"));
            context.check(&format!("{b}{a}x{a}"));
        }
    }
    for &m in marks {
        context.check(&format!("{m}\u{301}"));
        context.check(&format!("{m}x"));
    }
    context
}

/// Random texts: bases with marks after them (one at most after a base
/// that keeps its marks), half the bases from scripts' letters, half from
/// every code point; and the stated limit, judged as the same characters
/// in any order: two marks after a base that keeps them, and at the start.
fn random_texts(scalars: &[char], marks: &[char]) -> (Misses, Misses) {
    let is_mark = |c: char| marks.binary_search(&c).is_ok();
    let bases: Vec<char> = scalars
        .iter()
        .copied()
        .filter(|&c| c != '\0' && !is_mark(c))
        .collect();
    let letters: Vec<char> = [
        0x20..0x250,      // Latin
        0x370..0x530,     // Greek, Cyrillic
        0x531..0x588,     // Armenian
        0x5d0..0x5eb,     // Hebrew
        0x620..0x64b,     // Arabic
        0x904..0x93a,     // Devanagari
        0xe01..0xe31,     // Thai
        0x1e00..0x1f00,   // Latin Extended Additional
        0x3041..0x3097,   // hiragana
        0x30a1..0x30fb,   // katakana
        0xff01..0xffdd,   // fullwidth and halfwidth forms
        0x10400..0x10450, // Deseret
    ]
    .into_iter()
    .flatten()
    .filter_map(char::from_u32)
    .filter(|&c| !is_mark(c))
    .collect();
    let strips = |b: char| {
        fold::chars(&b.to_string())
            .next()
            .is_some_and(|f| f != '\0' && (f as u32) < 0x510)
    };
    let mut rng = Rng(0x853c_49e6_748f_ea9b);
    let mut random = Misses::default();
    let mut limit = Misses::default();
    for _ in 0..50_000 {
        let mut text = String::new();
        for _ in 0..=rng.below(5) {
            let b = if rng.next() & 1 == 0 {
                letters[rng.below(letters.len())]
            } else {
                bases[rng.below(bases.len())]
            };
            text.push(b);
            let most = if strips(b) { 3 } else { 1 };
            for _ in 0..rng.below(most + 1) {
                text.push(marks[rng.below(marks.len())]);
            }
        }
        random.check(&text);
        // The limit: two marks after a base that keeps them, and at the
        // start, the same characters as the OS's in any order.
        let b = letters[rng.below(letters.len())];
        let (m, n) = (marks[rng.below(marks.len())], marks[rng.below(marks.len())]);
        if !strips(b) {
            limit.check_by(&format!("{b}{m}{n}"), same_marks);
        }
        limit.check_by(&format!("{m}{n}"), same_marks);
    }
    (random, limit)
}
