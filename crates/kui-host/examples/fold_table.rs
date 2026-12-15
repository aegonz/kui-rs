//! Writes kui-locale's search-fold table (`src/fold/table.rs`) from the
//! OS's own folding (`CFStringFold`: case, diacritic and width insensitive,
//! no locale), so KUI's search folds as Finder's does (roadmap 1.9).
//!
//! ```text
//! cargo run -p kui-host --example fold_table [-- <path>]
//! ```
//!
//! It folds every code point alone, finds the marks (what folds to nothing
//! after `a`), the accents among them (also dropped after `€`), each mark's
//! form kept after a base (after `Ա`), each base's effect on the marks
//! after it (whether U+3099 and U+0301 survive it) and the characters whose
//! fold begins with ASCII (the parser's reject reads them). It checks the
//! base rule kui-locale's `fold` module applies against every base: a base
//! the rule misreads and the table cannot hold stops it with nothing
//! written.
//! What it writes depends on the OS version alone, which the table's header
//! names; kui-host's `fold_table_matches_os` test checks the table against
//! the OS. Opens no window.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use std::path::PathBuf;

    let path = std::env::args_os().nth(1).map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../kui-locale/src/fold/table.rs"),
        PathBuf::from,
    );
    match generate::table() {
        Ok(source) => {
            if let Err(e) = std::fs::write(&path, source) {
                eprintln!("{}: {e}", path.display());
                return std::process::ExitCode::FAILURE;
            }
            println!("wrote {}", path.display());
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("fold_table reads macOS's folding: macOS only");
}

#[cfg(target_os = "macos")]
mod generate {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::fmt::Write as _;

    use kui_host::app::locale_source::{os_fold, os_version};

    // The encoding, written into the table with it (`source`), which
    // kui-locale's `fold` module reads from there: a value outside the
    // surrogates is the one character a character folds to.
    const EXPAND: u16 = 0xd800;
    const KEEPS: u16 = 0xdffb;
    const MARK_FORMS: u16 = 0xdffc;
    const ACCENT_FORMS: u16 = 0xdffd;
    const MARK: u16 = 0xdffe;
    const ACCENT: u16 = 0xdfff;
    const LATIN_END: u32 = 0x250;
    const STRIP_END: u32 = 0x510;
    const BLOCK_BITS: u32 = 6;

    /// What the marks after a base do (`fold/mod.rs`'s `State`).
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum State {
        Strip,
        Plain,
        Keep,
    }

    /// The rule the fold applies (`fold/mod.rs`'s `after`): the state after
    /// a base that folds to `fold`.
    fn rule(base: char, fold: &[char]) -> State {
        let first = fold.first().map_or(0, |&c| c as u32);
        if first != 0 && first < STRIP_END {
            State::Strip
        } else if fold != [base] {
            State::Keep
        } else {
            State::Plain
        }
    }

    fn fold(text: &str) -> Vec<char> {
        os_fold(text).chars().collect()
    }

    fn one(c: char) -> String {
        c.to_string()
    }

    /// Expansions, each once, in first-seen order.
    #[derive(Default)]
    struct Pool {
        index: HashMap<Vec<char>, u16>,
        list: Vec<Vec<char>>,
    }

    impl Pool {
        /// The value of a fold: its character, or its expansion.
        fn value(&mut self, folded: &[char]) -> Result<u16, String> {
            if let [c] = folded
                && let Ok(v) = u16::try_from(*c as u32)
            {
                return Ok(v);
            }
            if folded.is_empty() {
                return Err("a character folds to nothing alone".to_owned());
            }
            if let Some(&v) = self.index.get(folded) {
                return Ok(v);
            }
            let v = u16::try_from(self.list.len())
                .ok()
                .and_then(|i| EXPAND.checked_add(i))
                .filter(|&v| v < KEEPS)
                .ok_or("too many expansions")?;
            self.index.insert(folded.to_vec(), v);
            self.list.push(folded.to_vec());
            Ok(v)
        }
    }

    pub(super) fn table() -> Result<String, String> {
        let scalars: Vec<char> = (0..=0x10_ffff).filter_map(char::from_u32).collect();
        // Every code point alone.
        let mut alone: BTreeMap<char, Vec<char>> = BTreeMap::new();
        for &c in &scalars {
            let f = fold(&one(c));
            if f != [c] {
                alone.insert(c, f);
            }
        }
        let folds_to = |c: char| alone.get(&c).cloned().unwrap_or_else(|| vec![c]);
        // The folds a reader asks about, shown as the OS gives them.
        for c in [
            'ß', 'ẞ', 'ﬁ', 'ﬀ', 'ı', 'İ', 'й', 'ё', 'ł', 'Ł', 'ø', 'æ', 'œ', 'ς', 'Ω', 'Å', 'Ａ',
            '＄', 'é', 'č', 'が', 'ｶ',
        ] {
            let f: String = folds_to(c).into_iter().collect();
            println!("{c} (U+{:04X}) folds to {f:?}", c as u32);
        }
        // The marks: what folds to nothing after a Latin letter; the
        // accents among them are dropped after a base that folds to itself
        // (`€`) too.
        let mut marks: BTreeSet<char> = BTreeSet::new();
        let mut accents: BTreeSet<char> = BTreeSet::new();
        for &m in &scalars {
            if fold(&format!("a{m}")) == ['a'] {
                marks.insert(m);
                if fold(&format!("€{m}")) == ['€'] {
                    accents.insert(m);
                }
            }
        }
        // Each mark's form kept after a base (`Ա` keeps every mark), the
        // same kept after `€` for a mark that is no accent.
        let mut kept: BTreeMap<char, Vec<char>> = BTreeMap::new();
        let mut errors = Vec::new();
        for &m in &marks {
            let after_capital = fold(&format!("Ա{m}"));
            let form = after_capital.get(1..).unwrap_or_default().to_vec();
            if !accents.contains(&m) {
                let after_euro = fold(&format!("€{m}"));
                if after_euro.get(1..) != Some(&form[..]) {
                    errors.push(format!(
                        "U+{:04X}: kept as {form:?} after Ա, {after_euro:?} after €",
                        m as u32
                    ));
                }
            }
            if form != [m] {
                kept.insert(m, form);
            }
        }
        // Each base's effect on the marks after it, against the rule.
        let mut keeps: BTreeSet<char> = BTreeSet::new();
        for &b in scalars.iter().filter(|b| !marks.contains(b)) {
            let base = folds_to(b);
            let probed = if fold(&format!("{b}\u{3099}")) == base {
                State::Strip
            } else if fold(&format!("{b}\u{301}")) == base {
                State::Plain
            } else {
                State::Keep
            };
            match (rule(b, &base), probed) {
                (r, p) if r == p => {}
                (State::Plain, State::Keep) => {
                    keeps.insert(b);
                }
                (r, p) => errors.push(format!(
                    "U+{:04X}: the rule says {r:?}, the OS {p:?}",
                    b as u32
                )),
            }
        }
        println!(
            "{} fold to others alone; {} marks, {} accents, {} kept in a form of their own; \
             {} bases keep their marks",
            alone.len(),
            marks.len(),
            accents.len(),
            kept.len(),
            keeps.len()
        );
        if !errors.is_empty() {
            return Err(format!(
                "{} characters the table cannot hold:\n{}",
                errors.len(),
                errors.join("\n")
            ));
        }
        // The characters from U+0250 whose fold at the start of a text
        // (alone: a mark folds as a letter there) begins with ASCII, as
        // runs of code points: the parser's reject reads them.
        let mut ascii_initial: Vec<(u32, u32)> = Vec::new();
        for (&c, f) in alone.range(char::from_u32(LATIN_END).ok_or("U+0250")?..) {
            if !f.first().is_some_and(char::is_ascii) {
                continue;
            }
            let cp = c as u32;
            match ascii_initial.last_mut() {
                Some((_, end)) if *end + 1 == cp => *end = cp,
                _ => ascii_initial.push((cp, cp)),
            }
        }
        encode(&alone, &marks, &accents, &kept, &keeps, &ascii_initial)
    }

    fn encode(
        alone: &BTreeMap<char, Vec<char>>,
        marks: &BTreeSet<char>,
        accents: &BTreeSet<char>,
        kept: &BTreeMap<char, Vec<char>>,
        keeps: &BTreeSet<char>,
        ascii_initial: &[(u32, u32)],
    ) -> Result<String, String> {
        let mut pool = Pool::default();
        let mut forms: Vec<(char, u16, u16)> = Vec::new();
        let mut value = |c: char, pool: &mut Pool| -> Result<Option<u16>, String> {
            let own = alone.get(&c);
            if marks.contains(&c) {
                let accent = accents.contains(&c);
                if own.is_none() && !kept.contains_key(&c) {
                    return Ok(Some(if accent { ACCENT } else { MARK }));
                }
                let alone_v = pool.value(own.map_or(&[c][..], Vec::as_slice))?;
                let kept_v = pool.value(kept.get(&c).map_or(&[c][..], Vec::as_slice))?;
                forms.push((c, alone_v, kept_v));
                return Ok(Some(if accent { ACCENT_FORMS } else { MARK_FORMS }));
            }
            if keeps.contains(&c) {
                return Ok(Some(KEEPS));
            }
            own.map(|f| pool.value(f))
                .transpose()
                .map_err(|e| format!("U+{:04X}: {e}", c as u32))
        };
        let mut latin = Vec::new();
        for cp in 0..LATIN_END {
            let c = char::from_u32(cp).ok_or("a Latin code point")?;
            if marks.contains(&c) {
                return Err(format!("U+{cp:04X} is a mark below U+{LATIN_END:04X}"));
            }
            latin.push(value(c, &mut pool)?.unwrap_or(cp as u16));
        }
        let mut pairs: Vec<(char, u16)> = Vec::new();
        for cp in LATIN_END..=0x10_ffff {
            let Some(c) = char::from_u32(cp) else {
                continue;
            };
            if let Some(v) = value(c, &mut pool)? {
                pairs.push((c, v));
            }
        }
        let blocks = 0x1_0000 >> BLOCK_BITS;
        let mut index = Vec::new();
        for block in 0..=blocks {
            let start = block << BLOCK_BITS;
            let n = pairs.iter().filter(|(c, _)| (*c as u32) < start).count();
            index.push(u16::try_from(n).map_err(|_| "too many keys")?);
        }
        let mut start = vec![0_u16];
        let mut chars = Vec::new();
        for e in &pool.list {
            chars.extend_from_slice(e);
            start.push(u16::try_from(chars.len()).map_err(|_| "too many expanded characters")?);
        }
        Ok(source(&Source {
            latin: &latin,
            index: &index,
            pairs: &pairs,
            start: &start,
            pool: &chars,
            forms: &forms,
            ascii_initial,
            counts: [
                alone.len(),
                marks.len(),
                accents.len(),
                kept.len(),
                keeps.len(),
            ],
        }))
    }

    struct Source<'a> {
        latin: &'a [u16],
        index: &'a [u16],
        pairs: &'a [(char, u16)],
        start: &'a [u16],
        pool: &'a [char],
        forms: &'a [(char, u16, u16)],
        /// Runs of the characters from U+0250 whose fold begins with ASCII.
        ascii_initial: &'a [(u32, u32)],
        /// Characters that fold to others alone, marks, accents, marks
        /// with a form of their own kept, bases that keep their marks.
        counts: [usize; 5],
    }

    fn rows<T>(out: &mut String, items: &[T], per_line: usize, item: impl Fn(&T) -> String) {
        for line in items.chunks(per_line) {
            let line: Vec<String> = line.iter().map(&item).collect();
            let _ = writeln!(out, "    {},", line.join(", "));
        }
    }

    fn ch(c: char) -> String {
        format!("'\\u{{{:x}}}'", c as u32)
    }

    fn source(t: &Source<'_>) -> String {
        let os = os_version();
        let [folds, marks, accents, kept, keeps] = t.counts;
        let mut out = String::new();
        let _ = write!(
            out,
            "//! kui-locale's search-fold table, generated: do not edit.
//!
//! Written by `cargo run -p kui-host --example fold_table` on {os},
//! from `CFStringFold` (case, diacritic and width insensitive, no locale).
//! The module above (`fold/mod.rs`) says how it is read.
//!
//! {folds} characters fold to others alone.
//! {marks} are marks, {accents} of them accents, {kept} kept in a form of their own.
//! {keeps} bases keep the marks after them against the rule.

/// The OS the table was generated on.
pub(super) const GENERATED_ON: &str = \"{os}\";

// The values, one `u16` each: a value outside the surrogates is the one
// character a character folds to; the surrogates name the rest.

/// The first value that names an expansion: `EXPAND + i` folds to
/// `POOL[START[i]..START[i + 1]]` (two or more characters, or one past
/// U+FFFF).
pub(super) const EXPAND: u16 = 0x{EXPAND:04x};
/// A character that folds to itself and keeps the marks after it (the OS's
/// few exceptions to the base rule, NUL among them).
pub(super) const KEEPS: u16 = 0x{KEEPS:04x};
/// A mark kept after a base that folds to itself, with forms of its own in
/// `FORMS`.
pub(super) const MARK_FORMS: u16 = 0x{MARK_FORMS:04x};
/// An accent dropped right after a base that folds to itself, with forms of
/// its own in `FORMS`.
pub(super) const ACCENT_FORMS: u16 = 0x{ACCENT_FORMS:04x};
/// A mark kept after a base that folds to itself.
pub(super) const MARK: u16 = 0x{MARK:04x};
/// An accent dropped right after a base that folds to itself.
pub(super) const ACCENT: u16 = 0x{ACCENT:04x};
/// Below this a character's value is `LATIN[c]`.
pub(super) const LATIN_END: u32 = 0x{LATIN_END:x};
/// A base whose fold begins below this (and above NUL) drops every mark
/// after it.
pub(super) const STRIP_END: u32 = 0x{STRIP_END:x};
/// The BMP's blocks in `INDEX`, of `1 << BLOCK_BITS` characters.
pub(super) const BLOCK_BITS: u32 = {BLOCK_BITS};

/// U+0000-U+{latin_end:04X}'s values, by character.
#[rustfmt::skip]
pub(super) static LATIN: [u16; {n_latin}] = [
",
            latin_end = LATIN_END - 1,
            n_latin = t.latin.len(),
        );
        rows(&mut out, t.latin, 12, |v| format!("0x{v:04x}"));
        let _ = write!(
            out,
            "];

/// For each 64-character block of the BMP, its first entry in `KEYS`; the
/// last is the first entry past U+FFFF.
#[rustfmt::skip]
pub(super) static INDEX: [u16; {}] = [
",
            t.index.len()
        );
        rows(&mut out, t.index, 12, |v| format!("{v}"));
        out.push_str(
            "];

/// The characters from U+0250 with a value, and their values, sorted.
#[rustfmt::skip]
const PAIRS: &[(char, u16)] = &[
",
        );
        rows(&mut out, t.pairs, 4, |(c, v)| {
            format!("({}, 0x{v:04x})", ch(*c))
        });
        let _ = write!(
            out,
            "];

/// `PAIRS`' characters, searched.
pub(super) static KEYS: [u32; PAIRS.len()] = keys(PAIRS);

/// `PAIRS`' values, by key.
pub(super) static VALUES: [u16; PAIRS.len()] = values(PAIRS);

/// Each expansion's first character in `POOL`, and the end.
#[rustfmt::skip]
pub(super) static START: [u16; {}] = [
",
            t.start.len()
        );
        rows(&mut out, t.start, 12, |v| format!("{v}"));
        let _ = write!(
            out,
            "];

/// The expansions' characters.
#[rustfmt::skip]
pub(super) static POOL: [char; {}] = [
",
            t.pool.len()
        );
        rows(&mut out, t.pool, 8, |&c| ch(c));
        let _ = write!(
            out,
            "];

/// The marks with forms of their own: alone at the start of a text, and
/// kept after a base.
#[rustfmt::skip]
pub(super) static FORMS: [(char, u16, u16); {}] = [
",
            t.forms.len()
        );
        rows(&mut out, t.forms, 2, |(c, a, k)| {
            format!("({}, 0x{a:04x}, 0x{k:04x})", ch(*c))
        });
        let _ = write!(
            out,
            "];

/// The characters from U+{LATIN_END:04X} whose fold at the start of a text
/// begins with an ASCII character (`ẞ`, `ﬁ`, `Ａ`, `≠`), as runs of code
/// points: no other character from there folds alike with an ASCII one
/// there.
#[rustfmt::skip]
pub(super) const ASCII_INITIAL: [(u32, u32); {}] = [
",
            t.ascii_initial.len()
        );
        rows(&mut out, t.ascii_initial, 4, |(lo, hi)| {
            format!("(0x{lo:04x}, 0x{hi:04x})")
        });
        out.push_str(
            "];

const fn keys<const N: usize>(pairs: &[(char, u16)]) -> [u32; N] {
    let mut out = [0; N];
    let mut i = 0;
    while i < N {
        out[i] = pairs[i].0 as u32;
        i += 1;
    }
    out
}

const fn values<const N: usize>(pairs: &[(char, u16)]) -> [u16; N] {
    let mut out = [0; N];
    let mut i = 0;
    while i < N {
        out[i] = pairs[i].1;
        i += 1;
    }
    out
}
",
        );
        out
    }
}
