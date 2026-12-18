//! The probe: the walk's cross-check, through the engine's own shaping.
//!
//! Every string over the alphabet of one to three characters
//! (19 + 361 + 6,859 = [`PROBE_STRINGS`]) is shaped as the engine shapes
//! it (`TextBuffer::new`, so cosmic-text word by word) at a size of the
//! face's units per em, and its glyphs are compared with its characters'
//! single shapes, field for field and bit for bit ([`matches_singles`]).
//! A string that fails names the characters it holds: any accepted set
//! holding all of them is unsafe.
//!
//! A failing string over the walk's set is a walker bug ([`accept`]): it
//! is counted in the digest, logged once, and fails the tests. The
//! accepted set is the walk's set less the fewest characters that clear
//! every such failure ([`largest_clear_subset`]).
//!
//! A mark ([`NUMERIC_MARKS`](super::NUMERIC_MARKS)) is probed on its first
//! use, apart (stage 2, [`accept_mark`]): every string of one to three
//! characters over the accepted alphabet and the mark that holds the mark
//! ([`MARK_STRINGS`] when the whole alphabet is accepted), for each mark
//! accepted before it the strings holding both ([`PAIR_STRINGS`]), and for
//! each two of those the three marks in each order ([`TRIPLES`]). A
//! failure rejects the mark alone.

use cosmic_text::{CacheKeyFlags, FontSystem as CosmicFontSystem, ShapeGlyph};

use super::table::NumericKey;
use super::walk::WalkReport;
use super::{
    ALL, ALPHABET, ALPHABET_LEN, CODES_LEN, FailClosed, NumericFace, ProofDigest, Single,
    alphabet_bits, code_char,
};
use crate::TextBuffer;
use crate::style::TextStyle;

/// The longest string the probe shapes.
pub(crate) const PROBE_LENGTH: usize = 3;

/// The strings the probe shapes: 19 + 19² + 19³.
pub(crate) const PROBE_STRINGS: u32 = {
    let n = ALPHABET_LEN as u32;
    n + n * n + n * n * n
};

/// The order characters are kept in when a probe failure must drop one:
/// the digits, then `.`, `-` and `,`, then the rest in alphabet order.
const KEEP_ORDER: &[u8; ALPHABET_LEN] = b"0123456789.-,+%:() ";

/// The strings stage 2 shapes for one mark beside the whole alphabet:
/// those of one to three characters over the alphabet and the mark that
/// hold the mark (20 + 20² + 20³ less stage 1's 7,239).
pub(crate) const MARK_STRINGS: u32 = {
    let n = ALPHABET_LEN as u32 + 1;
    n + n * n + n * n * n - PROBE_STRINGS
};

/// The strings stage 2 shapes for a mark beside each mark accepted before
/// it, over the whole alphabet: those of two or three characters holding
/// both (2 + 120).
pub(crate) const PAIR_STRINGS: u32 = {
    let both = ALPHABET_LEN as u32 + 2;
    let one = both - 1;
    let none = both - 2;
    (both * both + none * none - 2 * one * one)
        + (both * both * both + none * none * none - 2 * one * one * one)
};

/// The strings stage 2 shapes for a mark beside each two marks accepted
/// before it: the three in each order, as indices into the mark and the
/// two.
pub(crate) const TRIPLES: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [2, 0, 1],
    [1, 2, 0],
    [2, 1, 0],
];

const _: () = assert!(MARK_STRINGS == 1_181 && PAIR_STRINGS == 122);

/// Visit every string over the alphabet of `1..=max` characters, shortest
/// first, each in lexicographic index order.
pub(crate) fn for_each_string(max: usize, visit: impl FnMut(&[u8])) {
    for_each_string_over(&ALPHABET, max, visit);
}

/// Visit every string over `chars` of `1..=max` characters, shortest
/// first, each in lexicographic index order.
pub(crate) fn for_each_string_over(chars: &[u8], max: usize, mut visit: impl FnMut(&[u8])) {
    const LONGEST: usize = 8;
    let mut bytes = [0_u8; LONGEST];
    if chars.is_empty() {
        return;
    }
    for length in 1..=max.min(LONGEST) {
        let mut indices = [0_usize; LONGEST];
        'strings: loop {
            for (byte, index) in bytes.iter_mut().zip(&indices[..length]) {
                *byte = chars[*index];
            }
            visit(&bytes[..length]);
            // An odometer: the last position turns fastest.
            let mut position = length;
            while position > 0 {
                position -= 1;
                indices[position] += 1;
                if indices[position] < chars.len() {
                    continue 'strings;
                }
                indices[position] = 0;
            }
            break;
        }
    }
}

/// The glyphs of `text` shaped in `style`, as the engine shapes it, in
/// line order.
fn shaped_glyphs(buffer: &TextBuffer) -> impl Iterator<Item = &ShapeGlyph> {
    buffer
        .buffer()
        .lines
        .iter()
        .filter_map(|line| line.shape_opt())
        .flat_map(|line| &line.spans)
        .flat_map(|span| &span.words)
        .flat_map(|word| &word.glyphs)
}

/// What one face's singles are: each character's glyph, if it shapes
/// alone into one glyph of the face, and the face's line metrics.
struct Singles {
    single: [Single; ALPHABET_LEN],
    /// The characters whose single shape is one glyph of the face.
    valid: u32,
    /// The face's ascent and descent in ems, as cosmic-text stores them.
    metrics: Option<(f32, f32)>,
    /// The cache-key flags the first single in the face carried.
    flags: Option<CacheKeyFlags>,
}

/// The weight a shape in `style` gives its glyphs: the asked one, where
/// the key carries the weight the face draws (F-712).
fn asked_weight(style: &TextStyle) -> fontdb::Weight {
    fontdb::Weight(style.shape.weight.to_numeric())
}

/// Whether `glyph`, covering the bytes `at` of a shape asking for `asked`,
/// is `key`'s face's glyph with exactly the fields of `single`, and the
/// face's line metrics. cosmic-text gives every glyph the asked weight, so
/// the weight test is a guard: it holds unless that changes.
fn same_glyph(
    glyph: &ShapeGlyph,
    at: std::ops::Range<usize>,
    key: NumericKey,
    asked: fontdb::Weight,
    single: &Single,
    metrics: (f32, f32),
) -> bool {
    glyph.start == at.start
        && glyph.end == at.end
        && glyph.font_id == key.face.id
        && glyph.font_weight == asked
        && glyph.glyph_id == single.glyph
        && glyph.x_advance.to_bits() == single.adv.to_bits()
        && glyph.y_advance.to_bits() == 0.0_f32.to_bits()
        && glyph.x_offset.to_bits() == single.x_off.to_bits()
        && glyph.y_offset.to_bits() == single.y_off.to_bits()
        && glyph.ascent.to_bits() == metrics.0.to_bits()
        && glyph.descent.to_bits() == metrics.1.to_bits()
        && glyph.metrics_opt.is_none()
}

/// The single shapes of every character.
fn singles(fonts: &mut CosmicFontSystem, key: NumericKey, style: &TextStyle) -> Singles {
    let mut found = Singles {
        single: [Single::default(); ALPHABET_LEN],
        valid: 0,
        metrics: None,
        flags: None,
    };
    let asked = asked_weight(style);
    for (index, byte) in ALPHABET.iter().enumerate() {
        let text = [*byte];
        let text = std::str::from_utf8(&text).expect("ASCII");
        let buffer = TextBuffer::new(fonts, text, style, None);
        let mut glyphs = shaped_glyphs(&buffer);
        let (Some(glyph), None) = (glyphs.next(), glyphs.next()) else {
            continue;
        };
        // The line metrics and flags are the face's: a character that fell
        // back to another face is not valid and lends neither.
        if glyph.font_id != key.face.id || glyph.font_weight != asked {
            continue;
        }
        let single = Single {
            glyph: glyph.glyph_id,
            adv: glyph.x_advance,
            x_off: glyph.x_offset,
            y_off: glyph.y_offset,
        };
        let metrics = *found.metrics.get_or_insert((glyph.ascent, glyph.descent));
        let flags = *found.flags.get_or_insert(glyph.cache_key_flags);
        if glyph.glyph_id != 0
            && glyph.cache_key_flags == flags
            && same_glyph(glyph, 0..1, key, asked, &single, metrics)
        {
            found.single[index] = single;
            found.valid |= 1 << index;
        }
    }
    found
}

/// Whether `bytes`, shaped in `style`, is exactly its characters' singles.
fn matches_singles(
    fonts: &mut CosmicFontSystem,
    key: NumericKey,
    style: &TextStyle,
    singles: &Singles,
    bytes: &[u8],
) -> bool {
    let Some(metrics) = singles.metrics else {
        return false;
    };
    let text = std::str::from_utf8(bytes).expect("ASCII");
    let buffer = TextBuffer::new(fonts, text, style, None);
    let asked = asked_weight(style);
    let mut count = 0;
    for (position, glyph) in shaped_glyphs(&buffer).enumerate() {
        let Some(byte) = bytes.get(position) else {
            return false;
        };
        let Some(index) = super::alphabet_index(*byte) else {
            return false;
        };
        if !same_glyph(
            glyph,
            position..position + 1,
            key,
            asked,
            &singles.single[index],
            metrics,
        ) || Some(glyph.cache_key_flags) != singles.flags
        {
            return false;
        }
        count += 1;
    }
    count == bytes.len()
}

/// Prove `key`'s face from the walk's `report`: probe it in `style`, then
/// take the walk's set less the fewest characters that clear every walker
/// miss. `plant` fails the strings it returns `true` for.
pub(crate) fn accept(
    fonts: &mut CosmicFontSystem,
    key: NumericKey,
    style: &TextStyle,
    report: &WalkReport,
    plant: &dyn Fn(&[u8]) -> bool,
) -> NumericFace {
    let mut digest = ProofDigest {
        mapped: report.mapped,
        walk: report.safe,
        fail_closed: report.fail_closed,
        ..ProofDigest::default()
    };
    if report.safe == 0 {
        return NumericFace::rejecting(key, digest);
    }
    let found = singles(fonts, key, style);
    if found.metrics.is_none() {
        // No character shaped in the face at all: not a walk the probe
        // can check.
        digest.fail_closed = Some(FailClosed::NoFace);
        return NumericFace::rejecting(key, digest);
    }
    // The characters of each failing string, without repeats.
    let mut failures: Vec<u32> = Vec::new();
    let mut strings = 0_u32;
    let mut missed_strings = 0_u32;
    for_each_string(PROBE_LENGTH, |bytes| {
        strings += 1;
        let passes = !plant(bytes) && matches_singles(fonts, key, style, &found, bytes);
        if !passes {
            let bits = alphabet_bits(bytes);
            if bits & !report.safe == 0 {
                missed_strings += 1;
            }
            if !failures.contains(&bits) {
                failures.push(bits);
            }
        }
    });
    // The walk's glyph is the single's: a character whose single is not
    // one glyph of the face, or not the glyph the walk predicted, is a
    // walker miss of its own.
    let mispredicted = (0..ALPHABET_LEN)
        .filter(|index| {
            found.valid & (1 << index) == 0 || report.glyphs[*index] != found.single[*index].glyph
        })
        .fold(0, |bits, index| bits | 1 << index)
        & report.safe;
    let misses: Vec<u32> = (0..ALPHABET_LEN)
        .map(|index| 1 << index)
        .filter(|bit| mispredicted & bit != 0)
        .chain(
            failures
                .iter()
                .copied()
                .filter(|bits| bits & !report.safe == 0),
        )
        .collect();
    debug_assert_eq!(strings, PROBE_STRINGS, "every string up to three");
    let accepted = largest_clear_subset(report.safe, &misses);
    digest.strings = strings;
    digest.walker_misses = missed_strings + mispredicted.count_ones();
    digest.probe_dropped = report.safe & !accepted;
    if !misses.is_empty() {
        tracing::warn!(
            face = ?key.face,
            misses = misses.len(),
            dropped = digest.probe_dropped,
            "the numeric probe failed strings the static walk proved safe: a walker bug; \
             the characters involved take the normal shaper"
        );
    }
    let Some(metrics) = found.metrics else {
        return NumericFace::rejecting(key, digest);
    };
    NumericFace::new(key, accepted, &found.single, metrics, digest)
}

/// Stage 2: prove the mark at code index `mark` for `table`, the table of
/// `key`'s face that stage 1 (and the marks before) made, in `style`.
/// `predicted` is the walk's glyph for the mark: the walk proved it safe
/// beside the alphabet. `plant` fails the strings it returns `true` for.
///
/// The mark's single shape is read first; then every string of one to
/// three characters over the table's accepted alphabet and the mark that
/// holds the mark is shaped and compared with its singles; for each mark
/// the table accepted before, every such string over both marks that
/// holds both; and for each two of those, the three marks in each order.
/// Any failure is a walker miss and rejects the mark alone: the strings'
/// other characters were proved already. Returns the table with the mark
/// decided.
pub(crate) fn accept_mark(
    fonts: &mut CosmicFontSystem,
    key: NumericKey,
    style: &TextStyle,
    table: &NumericFace,
    mark: usize,
    predicted: u16,
    plant: &dyn Fn(&[u8]) -> bool,
) -> NumericFace {
    debug_assert!((ALPHABET_LEN..CODES_LEN).contains(&mark), "a mark's index");
    let bit = 1_u32 << mark;
    let code = super::NUMERIC_CODES[mark];
    let metrics = (table.ascent, table.descent);
    let asked = asked_weight(style);
    let mut encoded = [0_u8; 4];
    let alone = code_char(mark).encode_utf8(&mut encoded);
    let buffer = TextBuffer::new(fonts, alone, style, None);
    let found = {
        let mut glyphs = shaped_glyphs(&buffer);
        match (glyphs.next(), glyphs.next()) {
            (Some(glyph), None) if glyph.glyph_id != 0 => {
                let single = Single {
                    glyph: glyph.glyph_id,
                    adv: glyph.x_advance,
                    x_off: glyph.x_offset,
                    y_off: glyph.y_offset,
                };
                same_glyph(glyph, 0..alone.len(), key, asked, &single, metrics)
                    .then_some((single, glyph.cache_key_flags))
            }
            _ => None,
        }
    };
    let mut proof = table.proof;
    let Some((single, flags)) = found else {
        proof.walker_misses += 1;
        warn_mark_miss(key, code, 0);
        return table.with_mark(mark, None, proof);
    };
    if single.glyph != predicted {
        proof.walker_misses += 1;
        warn_mark_miss(key, code, 0);
        return table.with_mark(mark, None, proof);
    }
    let mut trial = *table;
    trial.glyph[mark] = single.glyph;
    trial.adv[mark] = single.adv;
    trial.x_off[mark] = single.x_off;
    trial.y_off[mark] = single.y_off;
    trial.accepted |= bit;
    let mut chars: Vec<u8> = (0..ALPHABET_LEN)
        .filter(|index| table.accepted & (1 << index) != 0)
        .map(|index| ALPHABET[index])
        .collect();
    chars.push(code);
    let mut failed = 0_u32;
    let mut shaped = 0_u32;
    let mut check = |codes: &[u8], fonts: &mut CosmicFontSystem| {
        shaped += 1;
        if plant(codes) || !matches_table(fonts, key, style, &trial, flags, codes) {
            failed += 1;
        }
    };
    for_each_string_over(&chars, PROBE_LENGTH, |codes| {
        if codes.contains(&code) {
            check(codes, fonts);
        }
    });
    let mut earlier = [0_u8; CODES_LEN - ALPHABET_LEN];
    let mut count = 0;
    for before in ALPHABET_LEN..CODES_LEN {
        let other = super::NUMERIC_CODES[before];
        if before == mark || table.accepted & (1 << before) == 0 {
            continue;
        }
        chars.push(other);
        for_each_string_over(&chars, PROBE_LENGTH, |codes| {
            if codes.contains(&code) && codes.contains(&other) {
                check(codes, fonts);
            }
        });
        chars.pop();
        earlier[count] = other;
        count += 1;
    }
    let earlier = &earlier[..count];
    for (at, &a) in earlier.iter().enumerate() {
        for &b in &earlier[at + 1..] {
            let three = [code, a, b];
            for order in TRIPLES {
                check(&order.map(|i| three[i])[..], fonts);
            }
        }
    }
    proof.mark_strings += shaped;
    if failed != 0 {
        proof.walker_misses += failed;
        warn_mark_miss(key, code, failed);
        return table.with_mark(mark, None, proof);
    }
    table.with_mark(mark, Some(single), proof)
}

/// Log a mark the walk proved and the probe failed: a walker bug.
fn warn_mark_miss(key: NumericKey, code: u8, strings: u32) {
    tracing::warn!(
        face = ?key.face,
        code,
        strings,
        "the numeric probe failed a mark the static walk proved safe: a walker bug; \
         figures holding it take the normal shaper"
    );
}

/// Whether `codes`, written as their characters and shaped in `style`, is
/// exactly `table`'s singles, each glyph carrying `flags`.
fn matches_table(
    fonts: &mut CosmicFontSystem,
    key: NumericKey,
    style: &TextStyle,
    table: &NumericFace,
    flags: CacheKeyFlags,
    codes: &[u8],
) -> bool {
    if codes.len() > PROBE_LENGTH {
        return false;
    }
    let mut text = String::with_capacity(codes.len() * 3);
    let mut ends = [0_usize; PROBE_LENGTH + 1];
    for (at, code) in codes.iter().enumerate() {
        let Some(index) = super::alphabet_index(*code) else {
            return false;
        };
        text.push(code_char(index));
        ends[at + 1] = text.len();
    }
    let buffer = TextBuffer::new(fonts, &text, style, None);
    let asked = asked_weight(style);
    let metrics = (table.ascent, table.descent);
    let mut count = 0;
    for (position, glyph) in shaped_glyphs(&buffer).enumerate() {
        let Some(code) = codes.get(position) else {
            return false;
        };
        let Some(index) = super::alphabet_index(*code) else {
            return false;
        };
        let single = Single {
            glyph: table.glyph[index],
            adv: table.adv[index],
            x_off: table.x_off[index],
            y_off: table.y_off[index],
        };
        if !same_glyph(
            glyph,
            ends[position]..ends[position + 1],
            key,
            asked,
            &single,
            metrics,
        ) || glyph.cache_key_flags != flags
        {
            return false;
        }
        count += 1;
    }
    count == codes.len()
}

/// The largest subset of `within` that holds no failing set of
/// `failures` whole: the fewest characters dropped, and among those the
/// drop that keeps [`KEEP_ORDER`]'s earliest characters. Only characters
/// that occur in a failure are searched.
pub(crate) fn largest_clear_subset(within: u32, failures: &[u32]) -> u32 {
    let mut minimal: Vec<u32> = failures
        .iter()
        .map(|bits| bits & ALL)
        .filter(|bits| bits & !within == 0)
        .collect();
    if minimal.is_empty() {
        return within;
    }
    if minimal.contains(&0) {
        // A failure with no character at all: nothing is safe.
        return 0;
    }
    minimal.sort_unstable();
    minimal.dedup();
    // A failing set that holds another is cleared with it.
    let all = minimal.clone();
    minimal.retain(|bits| {
        !all.iter()
            .any(|other| other != bits && bits & other == *other)
    });
    let candidates = minimal.iter().fold(0, |a, b| a | b);
    // Dropping a character costs a weight above every later character's
    // together: comparing weights compares drops by KEEP_ORDER.
    let weight = |drop: u32| -> u64 {
        (0..ALPHABET_LEN)
            .filter(|index| drop & (1 << index) != 0)
            .map(|index| {
                let rank = KEEP_ORDER
                    .iter()
                    .position(|byte| *byte == ALPHABET[index])
                    .expect("KEEP_ORDER holds the alphabet");
                1_u64 << (ALPHABET_LEN - rank)
            })
            .sum()
    };
    let mut best: Option<(u32, u64, u32)> = None;
    // Every subset of the candidates, as drops.
    let mut drop = candidates;
    loop {
        if minimal.iter().all(|bits| bits & drop != 0) {
            let rank = (drop.count_ones(), weight(drop), drop);
            if best.is_none_or(|known| (rank.0, rank.1) < (known.0, known.1)) {
                best = Some(rank);
            }
        }
        if drop == 0 {
            break;
        }
        drop = (drop - 1) & candidates;
    }
    best.map_or(0, |(_, _, drop)| within & !drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(text: &[u8]) -> u32 {
        alphabet_bits(text)
    }

    #[test]
    fn the_probe_visits_every_string_once() {
        let mut seen = std::collections::HashSet::new();
        let mut count = 0_u32;
        for_each_string(PROBE_LENGTH, |bytes| {
            count += 1;
            assert!(seen.insert(bytes.to_vec()), "{bytes:?} twice");
        });
        assert_eq!(count, PROBE_STRINGS);
        assert_eq!(PROBE_STRINGS, 7_239);
        assert!(seen.contains(b"1.5".as_slice()));
        assert!(seen.contains(b" ".as_slice()));
        assert!(!seen.contains(b"1234".as_slice()), "three at most");
    }

    #[test]
    fn a_failure_drops_its_least_kept_character() {
        let everything = ALL;
        assert_eq!(largest_clear_subset(everything, &[]), everything);
        // "1." fails: keep the digit, drop the point.
        assert_eq!(
            largest_clear_subset(everything, &[bits(b"1.")]),
            everything & !bits(b".")
        );
        // "1:" and "2:" fail: one drop (the colon) beats two (both digits).
        assert_eq!(
            largest_clear_subset(everything, &[bits(b"1:"), bits(b"2:")]),
            everything & !bits(b":")
        );
        // A failing single drops that character, whatever its rank.
        assert_eq!(
            largest_clear_subset(everything, &[bits(b"7")]),
            everything & !bits(b"7")
        );
        // A failure holding a character outside the set is cleared already.
        assert_eq!(
            largest_clear_subset(everything & !bits(b"%"), &[bits(b"1%")]),
            everything & !bits(b"%")
        );
        // "-," fails: '-' is kept before ','.
        assert_eq!(
            largest_clear_subset(everything, &[bits(b"-,")]),
            everything & !bits(b",")
        );
        // A superset of a failure needs no drop of its own.
        assert_eq!(
            largest_clear_subset(everything, &[bits(b"1."), bits(b"1.2")]),
            everything & !bits(b".")
        );
    }
}
