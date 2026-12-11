//! Test 22 (design note §9): kui-locale's fold table against the OS's own
//! folding (`CFStringFold`, case, diacritic and width insensitive, no
//! locale) over every code point, alone and in context.
//!
//! On the OS version the table was generated on ([`fold::GENERATED_ON`])
//! every case must agree. On another version the differences are the OS's
//! drift: the test prints them and passes, and `cargo run -p kui-host
//! --example fold_table` regenerates the table.
//!
//! The fold's stated limits are kept out of the cases and printed apart:
//! the OS puts several marks kept after one base in canonical order where
//! KUI keeps the order they are written in.

#![cfg(target_os = "macos")]

use kui_host::app::locale_source::{os_fold, os_version};
use kui_locale::fold;

fn kui(text: &str) -> String {
    fold::chars(text).collect()
}

/// The cases that disagree, a few of them kept to show.
#[derive(Default)]
struct Misses {
    count: usize,
    shown: Vec<String>,
}

impl Misses {
    fn check(&mut self, text: &str) {
        let (ours, theirs) = (kui(text), os_fold(text));
        if ours != theirs {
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

    // Every base's effect on a mark after it.
    let mut bases = Misses::default();
    for &b in scalars.iter().filter(|&&b| !is_mark(b)) {
        bases.check(&format!("{b}\u{301}"));
        bases.check(&format!("{b}\u{3099}"));
    }
    cases.push(("base and mark", bases));

    // Every mark after representative bases, alone and before a letter.
    let mut context = Misses::default();
    for b in [
        'a', 'Z', 'é', 'ß', 'Ω', 'ж', 'Ａ', 'ﬁ', '1', ' ', '€', 'ա', 'Ա', 'ก', 'क', 'ب', '가',
        'か', 'Ⱥ', '\u{ff00}',
    ] {
        for &m in &marks {
            context.check(&format!("{b}{m}"));
            context.check(&format!("{b}{m}x"));
        }
    }
    cases.push(("mark in context", context));

    // Random texts: bases with marks after them (one at most after a base
    // that keeps its marks, the fold's stated limit).
    let bases: Vec<char> = scalars
        .iter()
        .copied()
        .filter(|&c| c != '\0' && !is_mark(c))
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
            let b = bases[rng.below(bases.len())];
            text.push(b);
            let most = if strips(b) { 3 } else { 1 };
            for _ in 0..rng.below(most + 1) {
                text.push(marks[rng.below(marks.len())]);
            }
        }
        random.check(&text);
        // Two marks after a base that keeps them.
        let b = bases[rng.below(bases.len())];
        if !strips(b) {
            let (m, n) = (marks[rng.below(marks.len())], marks[rng.below(marks.len())]);
            limit.check(&format!("{b}{m}{n}"));
        }
    }
    cases.push(("random", random));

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
    // Informative: text in canonical order (as normalization leaves it)
    // folds alike either way.
    println!(
        "two marks kept after one base, KUI keeping the written order and the OS sorting: \
         {} differ, for example {}",
        limit.count,
        limit.shown.first().map_or("none", String::as_str)
    );
    if exact {
        assert_eq!(
            total, 0,
            "the table disagrees with the OS it was generated on"
        );
    } else if total > 0 {
        println!("{total} differences: the OS's folding drifted; regenerate the table");
    }
}
