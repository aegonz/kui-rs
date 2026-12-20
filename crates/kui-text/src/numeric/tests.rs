//! The numeric proof's tests: the walk on the test faces, the pin of
//! harfrust's default features, the probe against the walk, a planted
//! probe failure, publication, and the judge (`place` against the engine's
//! shape, bit for bit, on every string up to four characters).

use std::fmt::Write as _;
use std::sync::{Arc, Barrier};

use cosmic_text::CacheKeyFlags;
use cosmic_text::fallback::FontFallbackIter;
use read_fonts::types::F2Dot14;

use super::probe::{MARK_STRINGS, PAIR_STRINGS, PROBE_STRINGS, TRIPLES, for_each_string};
use super::table::{NumericKey, prove_mark, prove_walked, prove_with, wait_for_worker};
use super::walk::{HARFRUST_DEFAULT_FEATURES, WalkFeatures, WalkReport, walk};
use super::{
    ALL, ALPHABET, ALPHABET_LEN, FailClosed, GlyphPlace, MarkStatus, NUMERIC_CODES, NumericFace,
    alphabet_bits, snap_places, snaps_digit_pitch,
};
use crate::glyph_key::NO_FACE;
use crate::library::tests::{PLEX, TUFFY, bundled};
use crate::prewarm::{FontSpec, PREWARM_SAMPLE};
use crate::raster::FaceKey;
use crate::style::FontWeight;
use crate::text_buffer::text_style_to_attrs;
use crate::{FontLibrary, ShapedText, TextBuffer, TextEngine, TextStyle};

#[path = "../../tests/support/otf.rs"]
pub(crate) mod otf;

use otf::Face;

/// The code of U+00A0.
const NBSP: u8 = 0x80;
/// The code of U+202F.
const NNBSP: u8 = 0x81;
/// The code of U+2212.
const MINUS: u8 = 0x83;

fn bits(text: &[u8]) -> u32 {
    alphabet_bits(text)
}

fn index(byte: u8) -> usize {
    super::alphabet_index(byte).expect("an alphabet byte")
}

/// A library of `face` alone.
fn library_of(face: Face) -> FontLibrary {
    bundled()
        .font_data(face.data())
        .default_family(face.family())
        .build()
}

/// A single-line numeric style in `family` at 13 px: the kind a table
/// serves.
fn numeric_style(family: &str) -> TextStyle {
    TextStyle::default()
        .font_family(family)
        .font_size(13.0)
        .numeric()
        .max_lines(1)
}

/// The walk of `face` under `features`.
fn walked(face: Face, features: &WalkFeatures) -> WalkReport {
    walk(&face.data(), 0, &[], features)
}

/// The frame-start check as a frame makes it, kept out of line so a
/// disassembly of the optimized test binary can count its instructions.
#[inline(never)]
fn frame_start_check(engine: &mut TextEngine) -> bool {
    engine.drain_numeric()
}

/// Drain `engine` until the table of `id` lands from `library`'s worker.
fn wait_for_table(
    library: &FontLibrary,
    engine: &mut TextEngine,
    id: crate::StyleId,
) -> NumericFace {
    wait_for_worker(
        library,
        || {
            frame_start_check(engine);
            engine.numeric(id).copied()
        },
        "no numeric table landed",
    )
}

/// `style`'s table, proved synchronously on the calling test thread (F-419).
///
/// Table-contents tests use this so they never wait on the `QOS_CLASS_UTILITY`
/// background worker, which macOS starves behind default-QoS `rustc`/test runs
/// and `SIGSTOP` fences. Dedicated worker-path tests use [`prove_via_worker`]
/// and [`wait_for_table`].
fn prove_face(library: &FontLibrary, style: &TextStyle) -> NumericFace {
    prove_face_and_marks(library, style, &[], &|_| false)
}

/// [`prove_face`], then each of `marks` in order (stage 2), `plant`
/// failing the marks' strings it returns `true` for.
fn prove_face_and_marks(
    library: &FontLibrary,
    style: &TextStyle,
    marks: &[u8],
    plant: &dyn Fn(&[u8]) -> bool,
) -> NumericFace {
    let mut fonts = library.font_system();
    let spec = FontSpec::of(style);
    let spec_style = spec.text_style();
    let attrs = text_style_to_attrs(&spec_style);
    let matches = fonts.get_font_matches(&attrs);
    let face = FontFallbackIter::new(
        &mut fonts,
        &matches,
        &[&attrs.family],
        &[],
        PREWARM_SAMPLE,
        attrs.weight,
    )
    .next()
    .map(|font| FaceKey::drawn(&font, fonts.db(), attrs.weight))
    .expect("style resolves to a face");
    let key = NumericKey::of(&fonts, face, spec.style);
    let (mut raw, glyphs) = prove_walked(&mut fonts, face, spec, false, &|_| false);
    for code in marks {
        let mark = super::alphabet_index(*code).expect("a mark's code");
        raw = prove_mark(&mut fonts, (face, spec), &raw, mark, glyphs[mark], plant);
    }
    let (faces, tag) = library.face_table();
    let index = faces.index_of(face.id).unwrap_or(NO_FACE);
    let table = raw.with_flags(key.flags).placed(tag, index);
    assert_eq!(
        (table.tag, Some(table.index)),
        (tag, faces.index_of(table.face.id))
    );
    table
}

/// `style`'s table, proved on `library`'s background worker through an engine.
fn prove_via_worker(library: &FontLibrary, style: &TextStyle) -> NumericFace {
    let mut engine = TextEngine::new(library);
    engine.prewarm(&[FontSpec::of(style)]);
    let id = engine.style(style);
    let table = wait_for_table(library, &mut engine, id);
    // The engine's copy names its face as the engine's shapes do.
    let (faces, tag) = library.face_table();
    assert_eq!(
        (table.tag, Some(table.index)),
        (tag, faces.index_of(table.face.id))
    );
    table
}

/// The glyphs and advances of `text` shaped in `style`.
fn glyphs(library: &FontLibrary, style: &TextStyle, text: &str) -> Vec<(u16, f32)> {
    let mut fonts = library.font_system();
    let shaped = ShapedText::from_buffer(&TextBuffer::new(&mut fonts, text, style, None));
    shaped
        .glyph_runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .map(|glyph| (glyph.place().0.glyph_id(), glyph.w()))
        .collect()
}

/// A numeric style's glyph prewarm gives the `tnum` figures its shapes
/// draw, from its prewarm's sample, beside the cmap's proportional ones:
/// the face's 19 mapped characters and its ten tabular digits, in four
/// bins each.
#[test]
fn the_glyph_prewarm_gives_a_numeric_style_its_tabular_figures() {
    let library = library_of(Face::A);
    let mut declared = crate::DeclaredStyles::new();
    let id = declared.declare(&numeric_style(Face::A.family()));
    let (mut engine, _) = TextEngine::prepared(&library, &declared);
    let mut keys = Vec::new();
    engine.prewarm_glyphs(2.0, &mut keys);
    let glyphs: Vec<u16> = keys.iter().map(|key| key.glyph_id()).collect();
    for digit in b'0'..=b'9' {
        assert!(glyphs.contains(&otf::tabular(digit)), "{}", digit as char);
        assert!(glyphs.contains(&otf::glyph(digit)), "{}", digit as char);
    }
    assert_eq!(keys.len(), (ALPHABET_LEN + 10) * 4);
    let shaped = engine
        .shape("187.42 -0.05%", id, None, 2.0)
        .expect("declared");
    let mut drawn = 0;
    for run in shaped.displayed_runs() {
        for (key, _) in run.located() {
            assert!(keys.contains(&key), "{key:?}");
            drawn += 1;
        }
    }
    assert_eq!(drawn, 13, "every glyph a prewarmed key");
}

/// A numeric style's glyph prewarm gives a sign its features moved off
/// the cmap's glyph: face (a) whose `ccmp` takes `+` to the alternate
/// colon with no context, as a face's `tnum` may move its signs.
#[test]
fn the_glyph_prewarm_gives_a_numeric_style_its_moved_signs() {
    let library = bundled()
        .font_data(otf::with_rule(otf::Rule::Alternate))
        .default_family(otf::RULE_FAMILY)
        .build();
    let mut declared = crate::DeclaredStyles::new();
    let id = declared.declare(&numeric_style(otf::RULE_FAMILY));
    let (mut engine, _) = TextEngine::prepared(&library, &declared);
    let mut keys = Vec::new();
    engine.prewarm_glyphs(2.0, &mut keys);
    assert!(
        keys.iter().any(|key| key.glyph_id() == otf::COLON_ALT),
        "the moved `+`"
    );
    let shaped = engine.shape("+187.42", id, None, 2.0).expect("declared");
    let mut drawn = 0;
    for run in shaped.displayed_runs() {
        for (key, _) in run.located() {
            assert!(keys.contains(&key), "{key:?}");
            drawn += 1;
        }
    }
    assert_eq!(drawn, 7, "every glyph a prewarmed key");
}

/// For one price, an engine's shape, its table's placement and its glyph
/// prewarm give the same keys: the engine stamps the face index and tag
/// its table copied, and the prewarm holds them. All three carry one
/// hinting flag (F-305): hinted below 1.5x up to 24 device px, unhinted
/// from 1.5x or past 24 px, beside the table's synthesized italic.
#[test]
fn a_price_s_keys_agree_across_shape_table_and_prewarm() {
    let library = library_of(Face::A);
    let style = numeric_style(Face::A.family());
    // (style size, scale, italic, unhinted): 13 px at 1x and at 2x
    // (26 px), 32 px at 1x; 11 px at 2x (22 px: the scale alone unhints
    // it) and 24 px at 1x (the last hinted size); 20 px at 1.25x (25
    // device px: the device size, not the style's, unhints it) and 19 px
    // at 1.25x (23.75 px); then synthesized italic (the face is upright),
    // hinted and not.
    let cases = [
        (13.0, 1.0, false, false),
        (13.0, 2.0, false, true),
        (32.0, 1.0, false, true),
        (11.0, 2.0, false, true),
        (24.0, 1.0, false, false),
        (20.0, 1.25, false, true),
        (19.0, 1.25, false, false),
        (13.0, 1.0, true, false),
        (13.0, 2.0, true, true),
    ];
    let mut declared = crate::DeclaredStyles::new();
    let ids = cases.map(|(size, _, italic, _)| {
        let style = style.font_size(size);
        declared.declare(&if italic { style.italic() } else { style })
    });
    let (mut engine, _) = TextEngine::prepared(&library, &declared);
    let price = "187.42 -0.05%";
    // One table a face and slant, whatever the size and scale.
    let mut faces: [Option<NumericFace>; 2] = [None; 2];
    for ((size, scale, italic, unhinted), id) in cases.into_iter().zip(ids) {
        let case = format!("{size} px at {scale}x, italic {italic}");
        let table = wait_for_table(&library, &mut engine, id);
        let first = *faces[usize::from(italic)].get_or_insert(table);
        assert_eq!(table, first, "{case}: one table a face and slant");
        let slant = if italic {
            CacheKeyFlags::FAKE_ITALIC
        } else {
            CacheKeyFlags::empty()
        };
        assert_eq!(table.flags(), slant, "{case}");
        let flags = if unhinted {
            slant | CacheKeyFlags::DISABLE_HINTING
        } else {
            slant
        };
        let mut prewarmed = Vec::new();
        engine.prewarm_glyphs(scale, &mut prewarmed);
        let device = size * scale;
        let mut placed = [GlyphPlace::default(); 16];
        table
            .place(price.as_bytes(), device, &mut placed)
            .expect("every byte accepted");
        // The engine's shape takes the digit pitch where the table's
        // figure does.
        if snaps_digit_pitch(scale, device) {
            snap_places(&mut placed[..price.len()]);
        }
        let shaped = engine.shape(price, id, None, scale).expect("declared");
        let run = shaped.displayed_runs().first().expect("one line");
        let theirs: Vec<_> = run.located().collect();
        let ours: Vec<_> = placed[..price.len()]
            .iter()
            .map(|glyph| table.locate(glyph, device, scale, run.line_y()))
            .collect();
        assert_eq!(ours, theirs, "{case}");
        for (key, _) in &ours {
            assert!(prewarmed.contains(key), "{case}: {key:?}");
            assert_eq!(key.flags(), flags, "{case}: {key:?}");
        }
    }
}

/// A static face asked at two weights proves one table (F-712): a bold and
/// a regular numeric style both key on the face's own weight, so they share
/// its proof and its table, and the table places each style's figures at
/// the keys a shape and the glyph prewarm give that style: the bold style,
/// whose proof made the table, and the regular one, which reuses it. The
/// bold style is declared first, so the proof shapes its probe at 700 in a
/// face keyed at its own weight.
#[test]
fn a_static_face_proves_one_table_for_two_weights() {
    let library = library_of(Face::A);
    let regular = numeric_style(Face::A.family());
    let mut declared = crate::DeclaredStyles::new();
    let ids = [regular.bold(), regular].map(|style| declared.declare(&style));
    let (mut engine, _) = TextEngine::prepared(&library, &declared);
    let tables = ids.map(|id| wait_for_table(&library, &mut engine, id));
    assert_eq!(tables[0], tables[1], "one table for both weights");
    assert_eq!(library.numeric_store().proofs(), 1, "one proof for both");
    let figures = "187.42 -0.05%";
    let mut prewarmed = Vec::new();
    engine.prewarm_glyphs(1.0, &mut prewarmed);
    for (style, (id, table)) in ["bold", "regular"]
        .into_iter()
        .zip(ids.into_iter().zip(tables))
    {
        let mut placed = [GlyphPlace::default(); 16];
        table
            .place(figures.as_bytes(), 13.0, &mut placed)
            .expect("every byte accepted");
        snap_places(&mut placed[..figures.len()]);
        let shaped = engine.shape(figures, id, None, 1.0).expect("declared");
        let run = shaped.displayed_runs().first().expect("one line");
        let theirs: Vec<_> = run.located().collect();
        let ours: Vec<_> = placed[..figures.len()]
            .iter()
            .map(|glyph| table.locate(glyph, 13.0, 1.0, run.line_y()))
            .collect();
        assert_eq!(ours, theirs, "{style}");
        for (key, _) in &ours {
            assert!(prewarmed.contains(key), "{style}: {key:?}");
        }
    }
}

#[test]
fn a_context_free_tnum_substitution_keeps_digits() {
    let report = walked(Face::A, &WalkFeatures::numeric());
    assert_eq!(report.fail_closed, None);
    assert_eq!((report.mapped, report.safe), (ALL, ALL), "all 19");
    for digit in b'0'..=b'9' {
        assert_eq!(report.glyphs[index(digit)], otf::tabular(digit));
    }
    assert_eq!(report.glyphs[index(b'.')], otf::glyph(b'.'));
    // Control: with tnum off, the digits keep their proportional glyphs.
    let plain = walked(Face::A, &WalkFeatures::advanced());
    assert_eq!(plain.glyphs[index(b'3')], otf::glyph(b'3'));

    let library = library_of(Face::A);
    let table = prove_face(&library, &numeric_style(Face::A.family()));
    assert_eq!(
        library.numeric_store().proofs(),
        0,
        "synchronous prove_face runs on the test thread without spawning the worker"
    );
    assert_eq!(table.accepted, ALL);
    assert_eq!(table.glyph(b'3'), Some(otf::tabular(b'3')));
    let proof = table.proof();
    assert_eq!(
        (proof.walk, proof.walker_misses, proof.strings),
        (ALL, 0, PROBE_STRINGS)
    );
    // Tabular: every digit is 620 units, as cosmic-text stores it.
    let mut out = [GlyphPlace::default(); 4];
    let right = table.place(b"1234", 10.0, &mut out).expect("accepted");
    let w = 10.0_f32.mul_add(620.0 / f32::from(otf::UPEM), 0.0);
    assert_eq!(out.map(|glyph| glyph.w), [w; 4]);
    assert_eq!(right, ((w + w) + w) + w);
}

#[test]
fn calt_and_kern_off_accept_under_numeric_and_reject_under_advanced() {
    for face in [Face::B, Face::C] {
        assert_eq!(walked(face, &WalkFeatures::numeric()).safe, ALL, "{face:?}");
    }
    let calt = walked(Face::B, &WalkFeatures::advanced());
    assert_eq!(calt.safe, ALL & !bits(b":"), "the colon between digits");
    let kern = walked(Face::C, &WalkFeatures::advanced());
    assert_eq!(kern.safe, ALL & !bits(b":1"), "and the 1-1 pair");
    // Control: both rules are live in the shaper under the advanced style.
    let library = library_of(Face::C);
    let advanced = TextStyle::default()
        .font_family(Face::C.family())
        .font_size(13.0);
    let colon = glyphs(&library, &advanced, "1:2");
    assert_eq!(colon[1].0, otf::COLON_ALT, "calt fired");
    let pair = glyphs(&library, &advanced, "11");
    let single = glyphs(&library, &advanced, "1");
    assert_ne!(pair[0].1, single[0].1, "kern fired");
    // And off under the numeric style: the proof accepts every character.
    let table = prove_face(&library, &numeric_style(Face::C.family()));
    assert_eq!(table.accepted, ALL);
}

#[test]
fn dist_pair_rejects_its_characters() {
    let report = walked(Face::D, &WalkFeatures::numeric());
    assert_eq!(report.safe, ALL & !bits(b"1."));
    // Control: `dist` is on under the numeric style, and the pair is live.
    let library = library_of(Face::D);
    let style = numeric_style(Face::D.family());
    assert_ne!(
        glyphs(&library, &style, "1.")[0].1,
        glyphs(&library, &style, "1")[0].1
    );
    let table = prove_face(&library, &style);
    assert_eq!(table.accepted, ALL & !bits(b"1."));
    assert_eq!(table.proof().walker_misses, 0);
}

#[test]
fn a_mark_classed_glyph_is_rejected() {
    let report = walked(Face::E, &WalkFeatures::numeric());
    assert_eq!(report.safe, ALL & !bits(b"7"));
    // Control: face A differs only in the class, and keeps the 7.
    assert_ne!(
        walked(Face::A, &WalkFeatures::numeric()).safe & bits(b"7"),
        0
    );
    let table = prove_face(&library_of(Face::E), &numeric_style(Face::E.family()));
    assert_eq!(table.accepted, ALL & !bits(b"7"));
}

/// A face whose `ccmp` binds `1` before `/`: `/` (glyph 31) mapped, and
/// the `1` swapped for the alternate colon in that context only.
fn slash_context_face() -> Vec<u8> {
    let mut font = otf::Font::new("Kui Numeric Slash");
    let slash = otf::GLYPHS;
    font.advances.push(400);
    font.classes.push(1);
    font.cmap.push((u16::from(b'/'), slash));
    let mut gsub = otf::Layout::default();
    let nested = gsub.lookup(
        1,
        0,
        otf::single_subst(&[(otf::glyph(b'1'), otf::COLON_ALT)]),
    );
    let input: [&[u16]; 2] = [&[otf::glyph(b'1')], &[slash]];
    let lookup = gsub.lookup(5, 0, otf::context3(&input, &[(0, nested)]));
    gsub.feature(*b"ccmp", &[lookup]);
    font.gsub = Some(gsub);
    font.build()
}

/// The marks walk after the alphabet, each in one pass of its own: a face
/// without U+00A0 or U+202F draws both with its space's glyph, as
/// harfrust's normalizer does, and a mark a context binds to a digit is
/// left out, never the digit.
#[test]
fn marks_walk_after_the_alphabet() {
    let report = walked(Face::A, &WalkFeatures::numeric());
    assert_eq!(
        (report.mapped, report.safe),
        (ALL, ALL),
        "the alphabet as before"
    );
    assert_eq!(
        report.marks,
        bits(&[NBSP, NNBSP]),
        "both spaces through the space's glyph; the face maps no other mark"
    );
    for code in [NBSP, NNBSP] {
        assert_eq!(report.glyphs[index(code)], otf::glyph(b' '), "{code:#x}");
    }
    // Control: harfrust draws both in the face, with the space's glyph.
    let library = library_of(Face::A);
    let style = numeric_style(Face::A.family());
    let space = glyphs(&library, &style, "1 2")[1].0;
    for spaced in ["1\u{a0}2", "1\u{202f}2"] {
        assert_eq!(glyphs(&library, &style, spaced)[1].0, space, "{spaced:?}");
    }

    let data = slash_context_face();
    let report = walk(&data, 0, &[], &WalkFeatures::numeric());
    assert_eq!(
        report.safe, ALL,
        "the `1` stays: the walk's alphabet is stage 1's"
    );
    assert_eq!(report.marks & bits(b"/"), 0, "`/` goes with its context");
    assert_eq!(report.marks, bits(&[NBSP, NNBSP]));
    // Control: the context is live in the shaper.
    let library = bundled()
        .font_data(data)
        .default_family("Kui Numeric Slash")
        .build();
    let style = numeric_style("Kui Numeric Slash");
    assert_eq!(glyphs(&library, &style, "1/")[0].0, otf::COLON_ALT);
    assert_eq!(glyphs(&library, &style, "1")[0].0, otf::glyph(b'1'));
}

/// Test 29: stage 1 proves the alphabet alone (7,239 strings); a mark is
/// proved on its first use, in 1,181 strings beside the whole alphabet and
/// 122 more beside each mark accepted before; its table replaces the
/// face's and lands in the engine that asked, and in another of the
/// library once it asks (one drain); a failing mark string rejects the
/// mark alone, and the rejection lands too. Face A has neither U+00A0 nor
/// U+202F: both draw with the space's glyph, U+202F at half its advance,
/// as the engine's own shape.
#[test]
fn marks_proved_on_first_use() {
    use MarkStatus::{Accepted, Pending, Rejected};
    let library = library_of(Face::A);
    let style = numeric_style(Face::A.family());
    let mut declared = crate::DeclaredStyles::new();
    let id = declared.declare(&style);
    let (mut asker, _) = TextEngine::prepared(&library, &declared);
    let (mut other, _) = TextEngine::prepared(&library, &declared);
    let table = wait_for_table(&library, &mut asker, id);
    wait_for_table(&library, &mut other, id);
    assert_eq!(table.accepted, ALL);
    let proof = table.proof();
    assert_eq!(
        (proof.strings, proof.mark_strings),
        (PROBE_STRINGS, 0),
        "stage 1 alone"
    );
    // The walk proved the two spaces; the face lacks the other marks.
    assert_eq!((table.mark(NBSP), table.mark(NNBSP)), (Pending, Pending));
    assert_eq!((table.mark(b'/'), table.mark(0x83)), (Rejected, Rejected));
    assert_eq!(asker.numeric_mark(id, b'1'), Some(Accepted));
    assert_eq!(
        asker.numeric_mark(id, b'/'),
        Some(Rejected),
        "decided by stage 1"
    );
    assert_eq!(asker.numeric_mark(id, b'a'), Some(Rejected), "no code");
    assert!(
        !asker.numeric_pending(),
        "nothing asked yet: no load a frame"
    );

    let landed = asker.numeric_landed_count();
    let prove = |engine: &mut TextEngine, code: u8| {
        assert_eq!(
            engine.numeric_mark(id, code),
            Some(Pending),
            "{code:#x} asked"
        );
        wait_for_worker(
            &library,
            || {
                // A frame's check sees the mark's table land: an asked
                // mark keeps it looking.
                if engine.numeric_pending() {
                    frame_start_check(engine);
                }
                (engine.numeric_mark(id, code) != Some(Pending))
                    .then(|| *engine.numeric(id).unwrap())
            },
            "no mark's table landed",
        )
    };
    let table = prove(&mut asker, NBSP);
    assert_eq!(table.mark(NBSP), Accepted);
    assert!(
        asker.numeric_landed_count() > landed,
        "a replaced table lands as a new one"
    );
    assert_eq!(table.proof().mark_strings, MARK_STRINGS);
    assert_eq!(table.accepted & ALL, ALL, "the alphabet unchanged");
    let table = prove(&mut asker, NNBSP);
    assert_eq!(table.mark(NNBSP), Accepted);
    assert_eq!(table.proof().mark_strings, 2 * MARK_STRINGS + PAIR_STRINGS);
    assert!(!asker.numeric_pending(), "both decided: no load a frame");
    // U+202F as the engine shapes it: the space's glyph at half its advance.
    let mut out = [GlyphPlace::default(); 3];
    table
        .place(&[b'1', NNBSP, b'2'], 13.0, &mut out)
        .expect("accepted");
    let shaped = glyphs(&library, &style, "1\u{202f}2");
    let placed: Vec<(u16, u32)> = out.iter().map(|g| (g.glyph, g.w.to_bits())).collect();
    let theirs: Vec<(u16, u32)> = shaped.iter().map(|(g, w)| (*g, w.to_bits())).collect();
    assert_eq!(placed, theirs);
    let space = glyphs(&library, &style, " ")[0];
    assert_eq!((out[1].glyph, out[1].w), (space.0, space.1 / 2.0));

    // The engine that did not ask, holding stage 1's copy, takes the
    // marks' table in one drain once it asks.
    assert_eq!(
        other.numeric(id).map(|table| table.mark(NBSP)),
        Some(Pending)
    );
    assert_eq!(other.numeric_mark(id, NBSP), Some(Pending));
    assert!(other.drain_numeric(), "one drain");
    assert_eq!(other.numeric_mark(id, NBSP), Some(Accepted));
    assert_eq!(
        other.numeric_mark(id, NNBSP),
        Some(Accepted),
        "asked by the other"
    );
    assert!(!other.numeric_pending());

    // A failing string rejects the mark alone, and the rejection lands.
    let library = library_of(Face::A);
    library
        .numeric_store()
        .plant(Some(|codes| codes == [b'1', NBSP]));
    let (mut asker, _) = TextEngine::prepared(&library, &declared);
    let (mut other, _) = TextEngine::prepared(&library, &declared);
    wait_for_table(&library, &mut asker, id);
    wait_for_table(&library, &mut other, id);
    let prove = |engine: &mut TextEngine, code: u8| {
        assert_eq!(engine.numeric_mark(id, code), Some(Pending));
        wait_for_worker(
            &library,
            || {
                if engine.numeric_pending() {
                    frame_start_check(engine);
                }
                (engine.numeric_mark(id, code) != Some(Pending))
                    .then(|| *engine.numeric(id).unwrap())
            },
            "no mark's rejection landed",
        )
    };
    let table = prove(&mut asker, NBSP);
    assert_eq!((table.mark(NBSP), table.accepted), (Rejected, ALL));
    assert_eq!(table.proof().mark_strings, MARK_STRINGS);
    assert_eq!(table.proof().walker_misses, 1, "the one planted string");
    assert!(!asker.numeric_pending(), "a rejection ends the wait");
    assert_eq!(other.numeric_mark(id, NBSP), Some(Pending));
    assert!(other.drain_numeric());
    assert_eq!(other.numeric_mark(id, NBSP), Some(Rejected));
    assert!(!other.numeric_pending());
}

/// The marks on the bundled IBM Plex Sans, proved directly: the two spaces
/// are accepted, through the face's own glyphs or the space fallback, and
/// a first mark beside the whole alphabet shapes 1,181 strings; a third
/// mark, the minus sign, shapes its own beside each space and the three
/// marks in each order.
#[test]
fn plex_proves_its_marks() {
    let library = bundled()
        .font_data(PLEX)
        .default_family("IBM Plex Sans")
        .build();
    let style = numeric_style("IBM Plex Sans");
    let table = prove_face_and_marks(&library, &style, &[NBSP, NNBSP], &|_| false);
    assert_eq!(table.accepted & ALL, ALL);
    assert_eq!(
        (table.mark(NBSP), table.mark(NNBSP)),
        (MarkStatus::Accepted, MarkStatus::Accepted)
    );
    assert_eq!(table.proof().mark_strings, 2 * MARK_STRINGS + PAIR_STRINGS);
    assert_eq!(table.proof().walker_misses, 0);
    let table = prove_face_and_marks(&library, &style, &[NBSP, NNBSP, MINUS], &|_| false);
    assert_eq!(table.mark(MINUS), MarkStatus::Accepted);
    assert_eq!(
        table.proof().mark_strings,
        3 * MARK_STRINGS + 3 * PAIR_STRINGS + u32::try_from(TRIPLES.len()).unwrap()
    );
    assert_eq!(table.proof().walker_misses, 0);
}

/// The digit pitch on both paths (ruling B1 (c)): at 1x, 13 px, every
/// string of one to three codes Plex's table places (its alphabet and the
/// two spaces) has, through the engine's shape, the table's snapped
/// figure's glyph keys (x bins included), positions and width, so a
/// figure does not move when its table lands. Text no table could place
/// (Arabic-Indic digits, a letter) keeps the shaper's geometry.
#[test]
fn the_shaper_takes_the_tables_digit_pitch() {
    let library = bundled()
        .font_data(PLEX)
        .default_family("IBM Plex Sans")
        .build();
    let style = numeric_style("IBM Plex Sans");
    let table = prove_face_and_marks(&library, &style, &[NBSP, NNBSP], &|_| false);
    let codes: Vec<u8> = NUMERIC_CODES
        .into_iter()
        .filter(|code| table.accepts(*code))
        .collect();
    assert_eq!(codes.len(), ALPHABET_LEN + 2);
    let mut engine = TextEngine::new(&library);
    let id = engine.style(&style);
    assert!(snaps_digit_pitch(1.0, 13.0));
    let mut out = [GlyphPlace::default(); 3];
    let mut compared = 0;
    let mut mismatches = Vec::new();
    super::probe::for_each_string_over(&codes, 3, |bytes| {
        let text: String = bytes
            .iter()
            .map(|code| super::code_char(super::alphabet_index(*code).expect("a code")))
            .collect();
        table.place(bytes, 13.0, &mut out).expect("accepted");
        let right = snap_places(&mut out[..bytes.len()]);
        let shaped = engine.shape(&text, id, None, 1.0).expect("declared");
        let run = shaped.displayed_runs().first().expect("one line");
        let theirs: Vec<_> = run.located().collect();
        let ours: Vec<_> = out[..bytes.len()]
            .iter()
            .map(|glyph| table.locate(glyph, 13.0, 1.0, run.line_y()))
            .collect();
        compared += 1;
        let width = right.ceil();
        if ours != theirs || shaped.width() != width {
            mismatches.push(format!("{text:?}: {} against {}", shaped.width(), width));
        }
    });
    assert_eq!(compared, 21 + 21 * 21 + 21 * 21 * 21);
    assert!(
        mismatches.is_empty(),
        "{} of {compared}: {mismatches:?}",
        mismatches.len()
    );

    // Not a figure a table could place (digits past ASCII, a letter): the
    // shaper's own geometry, bit for bit.
    let mut fonts = library.font_system();
    let mut scaled = style;
    scaled.font_size = 13.0;
    for text in ["\u{661}\u{662}.\u{663}", "TEMP 184.25"] {
        let plain = engine_shape(&mut fonts, text, &scaled, 1.0);
        let shaped = engine.shape(text, id, None, 1.0).expect("declared");
        assert_eq!(layouts(shaped), layouts(&plain), "{text:?}");
        assert_eq!(shaped.width(), plain.width(), "{text:?}");
    }
}

/// Each glyph's pen and advance in `shaped`'s first line, as bits.
fn layouts(shaped: &ShapedText) -> Vec<[u32; 2]> {
    shaped.glyph_runs[0]
        .glyphs
        .iter()
        .map(|glyph| [glyph.x().to_bits(), glyph.w().to_bits()])
        .collect()
}

/// An ellipsized style's figure takes the digit pitch only while it still
/// fits its width (ruling amendment): at a width between the shaper's and
/// the pitch's, the shape keeps the shaper's geometry, whole and inside
/// the width, and the table's figure on the pitch is too wide there, so it
/// falls back to that same shape. Unbounded, the figure takes the pitch.
#[test]
fn an_ellipsized_figure_on_the_pitch_keeps_inside_its_width() {
    let library = bundled()
        .font_data(PLEX)
        .default_family("IBM Plex Sans")
        .build();
    let style = numeric_style("IBM Plex Sans").overflow(crate::TextOverflow::Ellipsis);
    let table = prove_face(&library, &style);
    let mut engine = TextEngine::new(&library);
    let id = engine.style(&style);
    let mut fonts = library.font_system();
    let mut scaled = style;
    scaled.font_size = 13.0;
    let mut out = [GlyphPlace::default(); 8];
    // The first run of digits the pitch widens past the shaper's width.
    let (text, plain, pitched) = (1..=8)
        .find_map(|n| {
            let text = &"12345678"[..n];
            let plain = engine_shape(&mut fonts, text, &scaled, 1.0);
            table.place(text.as_bytes(), 13.0, &mut out)?;
            let pitched = snap_places(&mut out[..n]).ceil();
            (pitched > plain.width()).then_some((text, plain, pitched))
        })
        .expect("a figure the pitch widens");
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let limit = plain.width() as u32;
    assert!(
        pitched > limit as f32,
        "the table's figure is too wide: it falls back"
    );
    let shaped = engine.shape(text, id, Some(limit), 1.0).expect("declared");
    assert!(
        !shaped.fit.truncated,
        "{text:?} whole at the shaper's width"
    );
    assert_eq!(
        layouts(shaped),
        layouts(&plain),
        "{text:?}: the shaper's geometry"
    );
    assert!(shaped.width() <= limit as f32, "no overflow");
    // The shape its width kept off the pitch is not the unbounded shape:
    // the cache does not serve it for a request with no width, nor the
    // unbounded shape for the width.
    let free = engine.shape(text, id, None, 1.0).expect("declared");
    assert_eq!(free.width(), pitched, "{text:?} unbounded takes the pitch");
    let again = engine.shape(text, id, Some(limit), 1.0).expect("declared");
    assert!(again.width() <= limit as f32, "no overflow after");
}

/// The mirror: a figure the pitch narrows, at a width between the pitch's
/// and the shaper's, fits whole on the pitch, as the table's figure does
/// there. The ellipsis search keeps it whole, from the line it shaped
/// (one shape), and the shape takes the pitch. A pixel narrower, it is
/// cut. Each width's geometry is one whether a shape with no width was
/// cached first or not.
#[test]
fn an_ellipsized_figure_the_pitch_narrows_draws_whole() {
    let library = bundled()
        .font_data(PLEX)
        .default_family("IBM Plex Sans")
        .build();
    let base = numeric_style("IBM Plex Sans").overflow(crate::TextOverflow::Ellipsis);
    let table = prove_face(&library, &base);
    let mut fonts = library.font_system();
    let mut out = [GlyphPlace::default(); 8];
    // The first size and run of digits the pitch narrows below the
    // shaper's width by a whole pixel's room.
    let (style, text, pitched) = (9_u8..=24)
        .flat_map(|size| (1..=8).map(move |n| (f32::from(size), n)))
        .find_map(|(size, n)| {
            let text = &"12345678"[..n];
            let style = base.font_size(size);
            let plain = engine_shape(&mut fonts, text, &style, 1.0);
            table.place(text.as_bytes(), size, &mut out)?;
            let pitched = snap_places(&mut out[..n]).ceil();
            (pitched < plain.width()).then_some((style, text, pitched))
        })
        .expect("a figure the pitch narrows");
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let limit = pitched as u32;
    // Each width's layout, in a fresh engine, `widths[0]` shaped first: a
    // miss shapes once, the first always misses.
    let shape = |widths: [Option<u32>; 2]| {
        let mut engine = TextEngine::new(&library);
        let id = engine.style(&style);
        let mut first = true;
        widths.map(|width| {
            let before = engine.shape_invocations();
            let shaped = Arc::clone(engine.shape(text, id, width, 1.0).expect("declared"));
            let made = engine.shape_invocations() - before;
            assert!(
                made == 1 || (made == 0 && !first),
                "{text:?} at {width:?}: {made} shapes"
            );
            first = false;
            let cut = width == Some(limit - 1);
            assert_eq!(shaped.fit.truncated, cut, "{text:?} at {width:?}: cut");
            if !cut {
                assert_eq!(
                    shaped.width(),
                    pitched,
                    "{text:?} at {width:?}: whole on the pitch"
                );
            }
            layouts(&shaped)
        })
    };
    let [bounded, free] = shape([Some(limit), None]);
    assert_eq!(bounded, free, "{text:?}: whole at {limit} as with no width");
    assert_eq!(
        shape([None, Some(limit)]),
        [free.clone(), free.clone()],
        "{text:?} at {limit}: in either order"
    );
    let [cut, whole] = shape([Some(limit - 1), None]);
    assert_eq!(whole, free, "{text:?}: with no width after a cut");
    assert_eq!(
        shape([None, Some(limit - 1)]),
        [free, cut],
        "{text:?} at {}: in either order",
        limit - 1
    );
}

#[test]
fn a_morx_face_is_rejected_whole() {
    for (name, data) in [("face f", Face::F.data()), ("Tuffy", TUFFY.to_vec())] {
        let report = walk(&data, 0, &[], &WalkFeatures::numeric());
        assert_eq!(report.fail_closed, Some(FailClosed::Morx), "{name}");
        assert_eq!(report.safe, 0, "{name}");
        assert_ne!(report.mapped, 0, "{name}: it maps the alphabet");
    }
    let table = prove_face(&library_of(Face::F), &numeric_style(Face::F.family()));
    let proof = table.proof();
    assert_eq!(
        (table.accepted, proof.strings, proof.fail_closed),
        (0, 0, Some(FailClosed::Morx)),
        "no probe, nothing accepted"
    );
    let mut out = [GlyphPlace::default(); 4];
    assert_eq!(table.place(b"12", 13.0, &mut out), None);
}

/// The glyphs of `text` shaped in `style`, as laid out: id, x, width and
/// offsets, as bits.
fn laid(library: &FontLibrary, style: &TextStyle, text: &str) -> Vec<[u32; 5]> {
    let mut fonts = library.font_system();
    let buffer = TextBuffer::new(&mut fonts, text, style, None);
    buffer
        .buffer()
        .layout_runs()
        .flat_map(|run| run.glyphs)
        .map(|layout| {
            [
                u32::from(layout.glyph_id),
                layout.x.to_bits(),
                layout.w.to_bits(),
                layout.x_offset.to_bits(),
                layout.y_offset.to_bits(),
            ]
        })
        .collect()
}

#[test]
fn each_kind_of_rule_rejects_the_characters_it_can_change() {
    use otf::Rule;
    let plain = library_of(Face::A);
    let plain_style = numeric_style(Face::A.family());
    // The rule, the characters the walk rejects, a string the rule acts
    // on, and whether the shaper then differs from face (a).
    let [close, dot] = [b')', b'.'].map(otf::glyph);
    // A backtrack: the glyph `tnum` leaves for `5`. cosmic-text shapes
    // each stretch between line-break opportunities alone (two ASCII
    // punctuation marks stay together only when the pair alone shapes
    // differently), so a rule sees `5` before `(`, where UAX #14 allows no
    // break, but not `:` before `(`.
    let five = otf::tabular(b'5');
    // The alternate colon, which no character maps to: a rule that needs
    // it cannot match.
    let none = otf::COLON_ALT;
    let rules: [(Rule, &[u8], &str, bool); 26] = [
        // A lookup that ignores base glyphs could match across any of them.
        (Rule::IgnoreBase, ALPHABET.as_slice(), "+", false),
        (Rule::RequiredLigature, b"12", "12", true),
        (Rule::Context, b"()", "()", true),
        (Rule::PairClasses, b"-,", "-,", true),
        (Rule::Multiple, b"%", "%", true),
        (Rule::Reverse, b":", ":+", true),
        (Rule::Cursive, b"()", "()", true),
        (Rule::MarkToBase, b",", ".,", true),
        // Context-free, but staged after `tnum` as harfrust stages `frac`.
        (Rule::RequiredFrac, b"", "5", true),
        // Plex's `0` lends the probe no metrics.
        (Rule::MissingZero, b"0", "0", true),
        // Context-free: the walk takes the first alternate, as harfrust
        // does at feature value 1.
        (Rule::Alternate, b"", "+", true),
        // `rand` is off under the numeric style.
        (Rule::RandomAlternate, b"", "+", false),
        (Rule::Context1(close), b"()", "()", true),
        (Rule::Context1(none), b"", "()", false),
        (Rule::Context2(close), b"()", "()", true),
        (Rule::Context2(none), b"", "()", false),
        // A backtrack or lookahead is matched, not changed.
        (Rule::Chained1(five, close), b"(", "5()", true),
        (Rule::Chained1(five, none), b"", "5()", false),
        (Rule::Chained1(none, close), b"", "5()", false),
        (Rule::Chained2(five, close), b"(", "5()", true),
        (Rule::Chained2(five, none), b"", "5()", false),
        (Rule::Chained2(none, close), b"", "5()", false),
        (Rule::MarkToLigature(dot), b",", ".,", true),
        (Rule::MarkToLigature(none), b"", ".,", false),
        // No change in the shaper: harfrust attaches a mark to a mark only
        // after a GDEF mark, so the walk's rejection is conservative. The
        // row cannot tell that from a lookup harfrust failed to read; the
        // broken copy shows the walk reaches the rule.
        (Rule::MarkToMark(dot), b",", ".,", false),
        (Rule::MarkToMark(none), b"", ".,", false),
    ];
    for (rule, rejected, text, changes) in rules {
        let data = otf::with_rule(rule);
        let report = walk(&data, 0, &[], &WalkFeatures::numeric());
        assert_eq!(report.safe, ALL & !bits(rejected), "{rule:?}");
        // Control: the rule is live in the shaper under the numeric style
        // (for IgnoreBase, its flag is: `+` keeps face (a)'s glyph).
        // IBM Plex Sans beside it: the face a character it lacks falls
        // back to.
        let library = bundled()
            .font_data(data)
            .font_data(PLEX)
            .default_family(otf::RULE_FAMILY)
            .build();
        let style = numeric_style(otf::RULE_FAMILY);
        let ours = laid(&library, &style, text);
        let theirs = laid(&plain, &plain_style, text);
        assert_eq!(
            ours != theirs,
            changes,
            "{rule:?}: {ours:?} against {theirs:?}"
        );
        let table = prove_face(&library, &style);
        let proof = table.proof();
        assert_eq!(
            (table.accepted, proof.walker_misses),
            (report.safe, 0),
            "{rule:?}"
        );
    }
}

#[test]
fn a_kerning_state_machine_over_the_alphabet_fails_closed() {
    use otf::Rule;
    // Legacy `kern` format 1, `kerx` format 1 (kerning) and format 4
    // (attachment). `%` keeps its cmap glyph: a digit's is gone after
    // `tnum`, before the machine runs.
    let machines: [fn(u16) -> Rule; 3] = [
        Rule::KernMachine,
        |glyph| Rule::KerxMachine(1, glyph),
        |glyph| Rule::KerxMachine(4, glyph),
    ];
    for machine in machines {
        let classed = otf::with_rule(machine(otf::glyph(b'%')));
        let report = walk(&classed, 0, &[], &WalkFeatures::numeric());
        assert_eq!(
            (report.fail_closed, report.safe),
            (Some(FailClosed::KerningStateMachine), 0),
            "{:?}",
            machine(otf::glyph(b'%'))
        );
        // Control: a machine that classes no alphabet glyph leaves the
        // face open.
        let elsewhere = otf::with_rule(machine(otf::COLON_ALT));
        let report = walk(&elsewhere, 0, &[], &WalkFeatures::numeric());
        assert_eq!((report.fail_closed, report.safe), (None, ALL));
    }
}

#[test]
fn a_random_alternate_is_rejected_where_rand_is_on() {
    let random = otf::with_rule(otf::Rule::RandomAlternate);
    let report = walk(&random, 0, &[], &WalkFeatures::advanced());
    assert_eq!(report.safe, ALL & !bits(b"+"));
    // Control: the same set under `ccmp` takes its first alternate.
    let first = walk(
        &otf::with_rule(otf::Rule::Alternate),
        0,
        &[],
        &WalkFeatures::advanced(),
    );
    assert_eq!(
        (first.safe, first.glyphs[index(b'+')]),
        (ALL, otf::COLON_ALT)
    );
    // And `rand` is live in the shaper under the advanced style.
    let library = bundled()
        .font_data(random)
        .default_family(otf::RULE_FAMILY)
        .build();
    let advanced = TextStyle::default()
        .font_family(otf::RULE_FAMILY)
        .font_size(13.0);
    assert_ne!(
        glyphs(&library, &advanced, "+")[0].0,
        otf::glyph(b'+'),
        "rand fired"
    );
}

#[test]
fn a_feature_variation_applies_off_the_default_instance() {
    use otf::{Condition, Rule};
    let swapped = ALL & !bits(b"+-");
    let at = |condition, coords: &[f32]| {
        let data = otf::with_rule(Rule::FeatureVariation(condition));
        let coords: Vec<F2Dot14> = coords.iter().copied().map(F2Dot14::from_f32).collect();
        walk(&data, 0, &coords, &WalkFeatures::numeric()).safe
    };
    // In the range (0.5 to 0.75, both ends in), `ccmp` reaches the `+ -`
    // ligature; outside it, and at the default instance, it reaches
    // nothing.
    for coords in [&[0.5][..], &[0.6], &[0.75]] {
        assert_eq!(at(Condition::Range, coords), swapped, "{coords:?}");
    }
    for coords in [&[0.25][..], &[0.9], &[0.0], &[]] {
        assert_eq!(at(Condition::Range, coords), ALL, "{coords:?}");
    }
    // With no condition set, or one whose only condition does not read,
    // the record holds at every instance but the default; a variable
    // value condition, or a set that does not read, never holds. Of two
    // records, the first that holds wins: at 0.25, the second.
    assert_eq!(at(Condition::RangeThenAlways, &[0.6]), swapped);
    for (condition, held) in [
        (Condition::Always, swapped),
        (Condition::Unknown, swapped),
        (Condition::VariableValue, ALL),
        (Condition::UnreadableSet, ALL),
        (Condition::RangeThenAlways, ALL & !bits(b"()")),
    ] {
        let walked = (at(condition, &[0.25]), at(condition, &[0.0]));
        assert_eq!(walked, (held, ALL), "{condition:?}");
    }
    // Control: cosmic-text sets `wght` from the style's weight. Bold is
    // 0.6 normalized and regular the default instance; the shaper and the
    // proof agree with the walk at both, for each condition.
    for (condition, at_bold) in [
        (Condition::Range, swapped),
        (Condition::Always, swapped),
        (Condition::Unknown, swapped),
        (Condition::VariableValue, ALL),
        (Condition::UnreadableSet, ALL),
        (Condition::RangeThenAlways, swapped),
    ] {
        let library = bundled()
            .font_data(otf::with_rule(Rule::FeatureVariation(condition)))
            .font_data(PLEX)
            .default_family(otf::RULE_FAMILY)
            .build();
        let regular = numeric_style(otf::RULE_FAMILY);
        let bold = numeric_style(otf::RULE_FAMILY).weight(FontWeight::Bold);
        let first = |style| glyphs(&library, style, "+-")[0].0;
        assert_eq!(
            (first(&regular), first(&bold) == otf::COLON_ALT),
            (otf::glyph(b'+'), at_bold != ALL),
            "{condition:?}"
        );
        for (style, accepted) in [(&regular, ALL), (&bold, at_bold)] {
            let table = prove_face(&library, style);
            assert_eq!(
                (table.accepted, table.proof().walker_misses),
                (accepted, 0),
                "{condition:?} {:?}",
                style.shape.weight
            );
        }
    }
}

/// The locked harfrust's `src/hb/ot_shape.rs`, from the cargo registry.
fn harfrust_source() -> String {
    let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock"))
        .expect("the workspace lock");
    let at = lock
        .find("name = \"harfrust\"\nversion = \"")
        .expect("harfrust in the lock");
    let version = lock[at..]
        .lines()
        .nth(1)
        .and_then(|line| line.split('"').nth(1))
        .expect("its version");
    let home = std::env::var_os("CARGO_HOME").map_or_else(
        || std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".cargo"),
        std::path::PathBuf::from,
    );
    let registry = home.join("registry").join("src");
    for index in std::fs::read_dir(&registry).expect("the registry") {
        let path = index
            .expect("a registry entry")
            .path()
            .join(format!("harfrust-{version}"))
            .join("src/hb/ot_shape.rs");
        if let Ok(source) = std::fs::read_to_string(&path) {
            return source;
        }
    }
    panic!("harfrust-{version} is not under {}", registry.display());
}

/// The features `collect_features` adds for a horizontal, left-to-right
/// run with the default shaper, in order, each with whether it is global.
/// The right-to-left and vertical features are left out (and must be
/// found).
fn default_features(source: &str) -> Vec<(String, bool)> {
    let start = source
        .find("pub fn collect_features")
        .expect("collect_features");
    let end = start
        + source[start..]
            .find("if !user_features.is_empty()")
            .expect("the end of the defaults");
    let body = &source[start..end];
    let tag_at = |text: &str, at: usize| text[at..at + 4].to_owned();
    let global = |flags: &str| flags.trim().starts_with("F_GLOBAL");
    let array = |name: &str| -> Vec<(String, bool)> {
        let at = body.find(&format!("static {name}")).expect(name);
        let block = &body[at..at + body[at..].find("];").expect("the array's end")];
        block
            .match_indices("hb_tag_t::new(b\"")
            .map(|(found, needle)| {
                let tag = found + needle.len();
                let flags = &block[tag + 7..];
                (
                    tag_at(block, tag),
                    global(&flags[..flags.find(')').expect("the entry's end")]),
                )
            })
            .collect()
    };
    let common = array("COMMON_FEATURES");
    let horizontal = array("HORIZONTAL_FEATURES");
    let statements = &body[body.find("let empty").expect("the statements")..];
    let patterns = [
        "enable_feature(hb_tag_t::new(b\"",
        "add_feature(hb_tag_t::new(b\"",
        "in COMMON_FEATURES",
        "in HORIZONTAL_FEATURES",
    ];
    let mut found: Vec<(usize, usize)> = patterns
        .iter()
        .enumerate()
        .flat_map(|(kind, pattern)| {
            statements
                .match_indices(pattern)
                .map(move |(at, _)| (at, kind))
        })
        .collect();
    found.sort_unstable();
    let mut out = Vec::new();
    for (at, kind) in found {
        let tag = at + patterns[kind].len();
        match kind {
            0 => out.push((tag_at(statements, tag), true)),
            1 => {
                let flags = &statements[tag + 7..];
                out.push((
                    tag_at(statements, tag),
                    global(&flags[..flags.find(',').expect("the flags")]),
                ));
            }
            2 => out.extend(common.iter().cloned()),
            _ => out.extend(horizontal.iter().cloned()),
        }
    }
    for other in ["rtla", "rtlm", "vert"] {
        let at = out
            .iter()
            .position(|(tag, _)| tag == other)
            .unwrap_or_else(|| panic!("{other} is among the defaults"));
        out.remove(at);
    }
    out
}

#[test]
fn the_default_feature_list_matches_harfrust() {
    let pinned: Vec<(String, bool)> = HARFRUST_DEFAULT_FEATURES
        .iter()
        .map(|(tag, global)| (String::from_utf8(tag.to_vec()).expect("ASCII"), *global))
        .collect();
    let source = harfrust_source();
    assert_eq!(default_features(&source), pinned);
    // Controls: a default added, and a default no longer global, are found.
    let added = source.replacen(
        "self.ot_map.enable_feature(hb_tag_t::new(b\"Buzz\")",
        "self.ot_map.enable_feature(hb_tag_t::new(b\"zero\"), empty, 1);\n        \
         self.ot_map.enable_feature(hb_tag_t::new(b\"Buzz\")",
        1,
    );
    assert_ne!(default_features(&added), pinned, "an added feature");
    let local = source.replacen(
        "(hb_tag_t::new(b\"dist\"), F_GLOBAL)",
        "(hb_tag_t::new(b\"dist\"), F_NONE)",
        1,
    );
    assert_ne!(added, source);
    assert_ne!(local, source);
    assert_ne!(default_features(&local), pinned, "a feature made local");
}

#[test]
fn probe_agrees_with_walker() {
    let mut faces: Vec<(String, FontLibrary, Vec<u8>)> = Face::ALL
        .iter()
        .map(|face| (face.family().to_owned(), library_of(*face), face.data()))
        .collect();
    faces.push((
        "IBM Plex Sans".to_owned(),
        bundled().font_data(PLEX).build(),
        PLEX.to_vec(),
    ));
    for (family, library, data) in &faces {
        let table = prove_face(library, &numeric_style(family));
        let report = walk(data, 0, &[], &WalkFeatures::numeric());
        let proof = table.proof();
        assert_eq!(proof.walker_misses, 0, "{family}: {proof:?}");
        assert_eq!(proof.walk, report.safe, "{family}");
        assert_eq!(proof.probe_dropped, 0, "{family}");
        assert_eq!(table.accepted, report.safe, "{family}");
        let strings = if report.safe == 0 { 0 } else { PROBE_STRINGS };
        assert_eq!(proof.strings, strings, "{family}");
    }
}

/// The one face of a library of one font, at its own weight: the weight a
/// static face draws (F-712).
fn only_face(library: &FontLibrary) -> FaceKey {
    let face = library.db.faces().next().expect("a face");
    FaceKey {
        id: face.id,
        weight: face.weight,
    }
}

/// A colour face gets no numeric table, failed closed before any walk:
/// its figures raster RGBA, which only the shaping path's colour runs
/// draw. The same face without its colour tables is walked (and fails
/// closed on its own `morx`, as Tuffy does).
#[test]
fn a_colour_face_fails_closed() {
    let colour = bundled()
        .font_data(crate::raster::color_tests::tuffy_with_colr())
        .default_family("Tuffy")
        .build();
    let plain = crate::library::tests::tuffy();
    let spec = FontSpec::of(&numeric_style("Tuffy"));
    let [colour, plain] = [&colour, &plain].map(|library| {
        let mut fonts = library.font_system();
        let face = only_face(library);
        prove_with(&mut fonts, face, spec, false, &|_| false)
    });
    assert_eq!(colour.proof().fail_closed, Some(FailClosed::ColorFace));
    assert_eq!(colour.accepted, 0);
    assert_eq!(plain.proof().fail_closed, Some(FailClosed::Morx));
}

#[test]
fn a_planted_probe_failure_drops_the_preferred_character() {
    let library = library_of(Face::A);
    let mut fonts = library.font_system();
    let face = only_face(&library);
    let spec = FontSpec::of(&numeric_style(Face::A.family()));
    let planted = prove_with(&mut fonts, face, spec, false, &|bytes| bytes == b"1.");
    let proof = planted.proof();
    assert_eq!(proof.walker_misses, 1, "{proof:?}");
    assert_eq!(proof.probe_dropped, bits(b"."), "the point, not the digit");
    assert_eq!(planted.accepted, ALL & !bits(b"."));
    // Control: nothing planted, nothing dropped.
    let clean = prove_with(&mut fonts, face, spec, false, &|_| false);
    assert_eq!((clean.accepted, clean.proof().walker_misses), (ALL, 0));
}

#[test]
fn numerics_take_the_normal_path_until_the_table_lands() {
    let library = library_of(Face::A);
    let barrier = Arc::new(Barrier::new(2));
    library.numeric_store().hold(Some(Arc::clone(&barrier)));
    let style = numeric_style(Face::A.family());
    let mut engine = TextEngine::new(&library);
    let early = engine.style(&style);
    engine.prewarm(&[FontSpec::of(&style)]);
    let late = engine.style(&style.color(kui_types::Color::RED));
    // The worker holds its table: nothing lands, and the shaper serves.
    assert!(!engine.drain_numeric());
    assert!(engine.numeric(early).is_none());
    assert!(engine.numeric(late).is_none());
    let before = engine.shape_invocations();
    assert!(
        engine
            .shape("187.42", early, None, 1.0)
            .expect("registered")
            .width()
            > 0.0
    );
    assert_eq!(engine.shape_invocations(), before + 1);
    barrier.wait();
    library.numeric_store().hold(None);
    let table = wait_for_table(&library, &mut engine, early);
    assert_eq!(table.accepted, ALL);
    assert_eq!(engine.numeric(late), Some(&table), "a style made after");
    assert!(!engine.drain_numeric(), "nothing new");
    // Off the UI thread, at utility QoS.
    assert_eq!(table.cost().utility_qos, cfg!(target_os = "macos"));
    // Control: a style no prewarm declared, and an advanced one, get none.
    let undeclared = engine.style(&style.font_size(20.0).weight(FontWeight::Bold));
    let advanced = engine.style(&TextStyle::default().font_family(Face::A.family()));
    assert!(engine.numeric(undeclared).is_none());
    assert!(engine.numeric(advanced).is_none());
}

#[test]
fn numeric_waker_fires_on_publish_and_unregisters_on_drop() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let library = library_of(Face::A);
    let barrier = Arc::new(Barrier::new(2));
    library.numeric_store().hold(Some(Arc::clone(&barrier)));
    let style = numeric_style(Face::A.family());

    let wakes_alive = Arc::new(AtomicUsize::new(0));
    let wakes_dropped = Arc::new(AtomicUsize::new(0));

    let mut alive = TextEngine::new(&library);
    {
        let counter = Arc::clone(&wakes_alive);
        alive.set_numeric_waker(move || {
            counter.fetch_add(1, Ordering::Release);
        });
    }
    let id = alive.style(&style);
    alive.prewarm(&[FontSpec::of(&style)]);

    let mut dropped = TextEngine::new(&library);
    {
        let counter = Arc::clone(&wakes_dropped);
        dropped.set_numeric_waker(move || {
            counter.fetch_add(1, Ordering::Release);
        });
    }
    // Drop the second engine before publication so its waker is unregistered.
    drop(dropped);

    assert!(!alive.drain_numeric());
    assert!(!alive.numeric_pending());
    assert_eq!(wakes_alive.load(Ordering::Acquire), 0);

    barrier.wait();
    library.numeric_store().hold(None);

    wait_for_worker(
        &library,
        || (wakes_alive.load(Ordering::Acquire) > 0).then_some(()),
        "numeric waker did not fire on publish",
    );
    assert_eq!(
        wakes_dropped.load(Ordering::Acquire),
        0,
        "dropped engine's waker must be unregistered"
    );
    assert!(
        alive.numeric_pending(),
        "pending() must report true once published and before drain"
    );
    assert!(alive.drain_numeric());
    assert!(!alive.numeric_pending(), "pending() clears after drain");
    assert!(alive.numeric(id).is_some());
    assert_eq!(alive.numeric_landed_count(), 1);
}

#[test]
fn numeric_status_and_shared_key_pending_transitions() {
    use crate::NumericStatus;

    let library = library_of(Face::A);
    let barrier = Arc::new(Barrier::new(2));
    library.numeric_store().hold(Some(Arc::clone(&barrier)));

    // Two distinct specs (regular upright vs bold-sized? No: same face & slant
    // at two different font sizes -> two FontSpecs sharing ONE NumericKey!).
    let base = numeric_style(Face::A.family());
    let mut engine = TextEngine::new(&library);
    let plain = engine.style(&TextStyle::default().font_family(Face::A.family()));
    let wrapping = engine.style(&base.max_lines(0));
    let undeclared = engine.style(&base.weight(FontWeight::Bold));
    let declared_a = engine.style(&base);
    let declared_b = engine.style(&base.font_size(18.0));

    // Before prewarm: every style is Unavailable and pending() is false.
    for id in [plain, wrapping, undeclared, declared_a, declared_b] {
        assert!(matches!(
            engine.numeric_status(id),
            Some((_, NumericStatus::Unavailable))
        ));
    }
    assert!(!engine.numeric_pending());

    // Prewarm two specs that map to the same NumericKey (upright Face::A,
    // regular vs synthetic-italic would be 2 keys; two sizes share 1 spec, so
    // also add an italic style on Face::A? Wait: FontSpec holds family/weight/
    // style/shaping, not size — so use two distinct families resolving to the
    // same default face: Face::A family and an unknown family falling back to
    // Face::A -> 2 distinct FontSpecs, 1 shared NumericKey!).
    let fallback_spec_style = numeric_style("Unregistered Fallback Alias");
    let declared_alias = engine.style(&fallback_spec_style);
    engine.prewarm(&[FontSpec::of(&base), FontSpec::of(&fallback_spec_style)]);
    assert_eq!(engine.numeric_declared_gen(), 2);

    // Initial drain observes 0 published tables and resets `seen = 0`.
    assert!(!engine.drain_numeric());
    assert!(!engine.numeric_pending());
    assert!(matches!(
        engine.numeric_status(plain),
        Some((_, NumericStatus::Unavailable))
    ));
    assert!(matches!(
        engine.numeric_status(wrapping),
        Some((_, NumericStatus::Unavailable))
    ));
    assert!(matches!(
        engine.numeric_status(undeclared),
        Some((_, NumericStatus::Unavailable))
    ));
    assert!(matches!(
        engine.numeric_status(declared_a),
        Some((_, NumericStatus::Pending))
    ));
    assert!(matches!(
        engine.numeric_status(declared_alias),
        Some((_, NumericStatus::Pending))
    ));

    barrier.wait();
    library.numeric_store().hold(None);

    wait_for_worker(
        &library,
        || engine.numeric_pending().then_some(()),
        "shared-key numeric table did not become pending",
    );
    assert!(engine.drain_numeric());
    assert!(
        !engine.numeric_pending(),
        "shared NumericKey across two declared specs must clear pending() once landed"
    );
    assert!(matches!(
        engine.numeric_status(declared_a),
        Some((_, NumericStatus::Ready(_)))
    ));
    assert!(matches!(
        engine.numeric_status(declared_b),
        Some((_, NumericStatus::Ready(_)))
    ));
    assert!(matches!(
        engine.numeric_status(declared_alias),
        Some((_, NumericStatus::Ready(_)))
    ));
    assert!(matches!(
        engine.numeric_status(undeclared),
        Some((_, NumericStatus::Unavailable))
    ));
}

#[test]
fn engines_of_one_library_share_one_proof() {
    let library = library_of(Face::A);
    let style = numeric_style(Face::A.family());
    let tables: Vec<NumericFace> = (0..2).map(|_| prove_via_worker(&library, &style)).collect();
    assert_eq!(tables[0], tables[1]);
    assert_eq!(
        tables[0].with_cost(super::ProofCost::default()),
        prove_face(&library, &style).with_cost(super::ProofCost::default()),
        "worker and synchronous proof produce identical NumericFace"
    );
    assert_eq!(library.numeric_store().proofs(), 1, "one proof per face");
    // An engine built after the proof landed takes it with no new proof,
    // and an italic style in this upright face gets synthesized italic.
    let italic = style.italic();
    let mut engine = TextEngine::new(&library);
    // It reads the board once before declaring: the declaration must make
    // it read the board again, since no new table will land.
    assert!(!engine.drain_numeric(), "nothing declared yet");
    engine.prewarm(&[FontSpec::of(&style), FontSpec::of(&italic)]);
    let (upright, slanted) = (engine.style(&style), engine.style(&italic));
    let upright = wait_for_table(&library, &mut engine, upright);
    let slanted_table = wait_for_table(&library, &mut engine, slanted);
    assert_eq!(library.numeric_store().proofs(), 1);
    assert_eq!(upright.flags(), CacheKeyFlags::empty());
    assert_eq!(slanted_table.flags(), CacheKeyFlags::FAKE_ITALIC);
    // Control: the flag is the one cosmic-text sets on the shape.
    let shaped = engine.shape("12", slanted, None, 1.0).expect("registered");
    let glyph = shaped.glyph_runs[0].glyphs[0];
    assert_eq!(glyph.place().0.flags(), slanted_table.flags());
    assert_eq!(slanted_table.with_flags(CacheKeyFlags::empty()), upright);
}

#[test]
fn place_takes_only_accepted_characters() {
    let table = prove_face(&library_of(Face::D), &numeric_style(Face::D.family()));
    let mut out = [GlyphPlace::default(); 8];
    assert_eq!(table.place(b"", 13.0, &mut out), None, "empty");
    assert_eq!(
        table.place(b"2345", 13.0, &mut out[..3]),
        None,
        "longer than out"
    );
    assert_eq!(
        table.place(b"2.5", 13.0, &mut out),
        None,
        "a rejected point"
    );
    assert_eq!(
        table.place(b"2/5", 13.0, &mut out),
        None,
        "not in the alphabet"
    );
    assert_eq!(
        table.place("2\u{e9}".as_bytes(), 13.0, &mut out),
        None,
        "not ASCII"
    );
    assert!(table.place(b"(23 45)%", 13.0, &mut out).is_some());
    assert!(table.accepts(b'2') && !table.accepts(b'1') && !table.accepts(b'/'));
    assert_eq!(table.glyph(b'1'), None);
    assert_eq!(table.glyph(b'2'), Some(otf::tabular(b'2')));
}

/// The table against the shape on strings longer than the judge's, with
/// spaces: those whose cosmic-text line width lands past the next whole
/// pixel of their glyph edge in Plex (the engine tests' `PAST_THE_EDGE`),
/// at the device sizes they were found at. Single-line text keeps the edge
/// (`measure_buffer`), so the widths still agree.
#[test]
fn the_table_places_long_strings_at_the_shapes_width() {
    let library = bundled().font_data(PLEX).build();
    let style = numeric_style("IBM Plex Sans");
    let table = prove_face(&library, &style);
    let mut fonts = library.font_system();
    let mut out = [GlyphPlace::default(); 32];
    for (text, size, scale) in [
        ("12.5% 100% 12.5% 100%", 10.9375, 1.25),
        ("12.5% 187.42 12.5% 187.42", 20.0, 1.0),
        ("12.5% 187.42 12.5% 187.42", 28.0, 2.0),
        ("12.5% 3.14159 12.5% 3.14159", 20.0, 1.0),
    ] {
        let mut scaled = style;
        scaled.font_size = size;
        let right = table
            .place(text.as_bytes(), size, &mut out)
            .unwrap_or_else(|| panic!("{text:?}: the table places every byte"));
        let (buffer, shaped) = engine_shape_with_buffer(&mut fonts, text, &scaled, scale);
        let line_height = size * scaled.shape.line_height;
        assert_eq!(
            differs(
                &table,
                &buffer,
                &shaped,
                &out[..text.len()],
                right,
                (size, scale),
                line_height
            ),
            None,
            "{text:?} at {size} px"
        );
    }
}

/// What [`judge`] found.
struct Judged {
    compared: u64,
    mismatches: Vec<String>,
}

/// Every string over the alphabet of up to `longest` characters: placed by
/// `table` and shaped by the engine's path in `style` (whose table it is)
/// at scales 1 and 2. A string `table` accepts must match bit for bit;
/// one it does not must be refused.
fn judge(table: &NumericFace, library: &FontLibrary, style: &TextStyle, longest: usize) -> Judged {
    let mut fonts = library.font_system();
    let mut judged = Judged {
        compared: 0,
        mismatches: Vec::new(),
    };
    let mut out = [GlyphPlace::default(); 8];
    for scale in [1.0, 2.0] {
        let mut scaled = *style;
        scaled.font_size *= scale;
        let size = scaled.font_size;
        let line_height = size * scaled.shape.line_height;
        for_each_string(longest, |bytes| {
            let text = std::str::from_utf8(bytes).expect("ASCII");
            let placed = table.place(bytes, size, &mut out);
            let accepted = bytes.iter().all(|byte| table.accepts(*byte));
            let Some(right) = placed else {
                if accepted {
                    judged.mismatches.push(format!("{text:?}: refused"));
                }
                return;
            };
            if !accepted {
                judged.mismatches.push(format!("{text:?}: placed"));
                return;
            }
            judged.compared += 1;
            let (buffer, shaped) = engine_shape_with_buffer(&mut fonts, text, &scaled, scale);
            let placed = &out[..bytes.len()];
            if let Some(why) = differs(
                table,
                &buffer,
                &shaped,
                placed,
                right,
                (size, scale),
                line_height,
            ) {
                judged
                    .mismatches
                    .push(format!("{text:?} at {size} px: {why}"));
            }
        });
    }
    judged
}

/// `text` in `scaled`, a style already at `scale`, shaped with no width
/// as the engine's shape at `scale` is: its glyphs carry the hinting flag
/// of the scale and the size (F-305).
fn engine_shape(
    fonts: &mut cosmic_text::FontSystem,
    text: &str,
    scaled: &TextStyle,
    scale: f32,
) -> ShapedText {
    engine_shape_with_buffer(fonts, text, scaled, scale).1
}

/// Like [`engine_shape`], also returning the cosmic [`TextBuffer`] so
/// [`differs`] can check both cosmic layout fields (`x_offset`, `y_offset`,
/// `y`, `font_id`) and the compact `PositionedGlyph` fields + kept place.
fn engine_shape_with_buffer(
    fonts: &mut cosmic_text::FontSystem,
    text: &str,
    scaled: &TextStyle,
    scale: f32,
) -> (TextBuffer, ShapedText) {
    let hinting = crate::raster::hinting(scale, scaled.font_size);
    let buffer = TextBuffer::with_flags(fonts, text, scaled, None, hinting);
    let shaped = ShapedText::from_buffer(&buffer);
    (buffer, shaped)
}

/// How `placed` differs from `shaped`, if it does: `size` in device
/// pixels at `scale`.
fn differs(
    table: &NumericFace,
    buffer: &TextBuffer,
    shaped: &ShapedText,
    placed: &[GlyphPlace],
    right: f32,
    (size, scale): (f32, f32),
    line_height: f32,
) -> Option<String> {
    let [run] = shaped.glyph_runs.as_slice() else {
        return Some(format!("{} lines", shaped.glyph_runs.len()));
    };
    let mut cosmic_runs = buffer.buffer().layout_runs();
    let (Some(cosmic_run), None) = (cosmic_runs.next(), cosmic_runs.next()) else {
        return Some("cosmic layout run count mismatch".into());
    };
    if run.glyphs.len() != placed.len() || cosmic_run.glyphs.len() != placed.len() {
        return Some(format!(
            "{}/{} glyphs",
            run.glyphs.len(),
            cosmic_run.glyphs.len()
        ));
    }
    let baseline = table.baseline(size, line_height);
    if run.line_y.to_bits() != baseline.to_bits() {
        return Some(format!("baseline {} against {baseline}", run.line_y));
    }
    if shaped.size.width != right.ceil() {
        return Some(format!("width {} against {right}", shaped.size.width));
    }
    for (position, ((glyph, theirs), ours)) in run
        .glyphs
        .iter()
        .zip(cosmic_run.glyphs.iter())
        .zip(placed)
        .enumerate()
    {
        let same = |a: f32, b: f32| a.to_bits() == b.to_bits();
        let fields = [
            ("glyph", theirs.glyph_id == ours.glyph),
            ("x", same(theirs.x, ours.x) && same(glyph.x(), ours.x)),
            ("w", same(theirs.w, ours.w) && same(glyph.w(), ours.w)),
            ("x_offset", same(theirs.x_offset, ours.x_offset)),
            ("y_offset", same(theirs.y_offset, ours.y_offset)),
            ("y", same(theirs.y, 0.0)),
            (
                "face",
                theirs.font_id == table.face.id && theirs.font_weight == table.face.weight,
            ),
            (
                "flags",
                theirs.cache_key_flags == table.flags() | crate::raster::hinting(scale, size),
            ),
            ("size", same(theirs.font_size, size)),
            (
                "bytes",
                (theirs.start, theirs.end) == (position, position + 1)
                    && (glyph.start(), glyph.end()) == (position, position + 1)
                    && !glyph.is_rtl(),
            ),
        ];
        if let Some((field, _)) = fields.iter().find(|(_, equal)| !equal) {
            return Some(format!(
                "glyph {position}: {field}: {theirs:?} against {ours:?}"
            ));
        }
        let ours = table.locate(ours, size, scale, baseline);
        // A shape made outside an engine names no face: name it as the
        // engine that copied the table would.
        let mut named = *glyph;
        named.set_face(table.tag, table.index);
        let theirs = named.place();
        if ours != theirs {
            return Some(format!(
                "glyph {position}: located {ours:?} against {theirs:?}"
            ));
        }
    }
    None
}

/// The strings over `accepted` of one to `longest` characters, at the two
/// scales.
fn expected_strings(accepted: u32, longest: u32) -> u64 {
    let n = u64::from(accepted.count_ones());
    2 * (1..=longest).map(|length| n.pow(length)).sum::<u64>()
}

#[test]
fn the_judge_finds_no_mismatch_on_the_test_faces() {
    let mut faces: Vec<(String, FontLibrary)> = Face::ALL
        .iter()
        .map(|face| (face.family().to_owned(), library_of(*face)))
        .collect();
    // A real face, whose GSUB and GPOS carry live rules.
    faces.push((
        "IBM Plex Sans".to_owned(),
        bundled().font_data(PLEX).build(),
    ));
    for (family, library) in &faces {
        let style = numeric_style(family);
        let table = prove_face(library, &style);
        let judged = judge(&table, library, &style, 4);
        if table.proof().fail_closed.is_none() {
            assert_ne!(table.accepted & bits(b"0123456789"), 0, "{family}");
        }
        println!("{family}: accepts {:?}", accepted_text(table.accepted));
        assert_eq!(
            judged.mismatches,
            Vec::<String>::new(),
            "{family}: {} mismatches",
            judged.mismatches.len()
        );
        assert_eq!(
            judged.compared,
            expected_strings(table.accepted, 4),
            "{family}"
        );
    }
    assert_eq!(
        expected_strings(ALL, 4),
        2 * 137_560,
        "every string up to four"
    );
}

#[test]
fn the_judge_catches_a_table_one_unit_off() {
    let library = library_of(Face::A);
    let style = numeric_style(Face::A.family());
    let table = prove_face(&library, &style);
    let at = index(b'5');
    let mut off = table;
    off.adv[at] += 1.0 / f32::from(otf::UPEM);
    let judged = judge(&off, &library, &style, 2);
    assert!(
        judged.mismatches.iter().any(|why| why.contains("\"5\"")),
        "{:?}",
        judged.mismatches.first()
    );
    let mut moved = table;
    moved.y_off[at] = 0.25;
    assert!(!judge(&moved, &library, &style, 1).mismatches.is_empty());
    // Control: the table as proved has no mismatch.
    assert!(judge(&table, &library, &style, 2).mismatches.is_empty());
}

/// This machine's faces the judge reads, when they are installed.
fn system_fonts() -> Vec<std::path::PathBuf> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let mut paths = vec![home.join("Library/Fonts/JetBrainsMonoNerdFont-Regular.ttf")];
    paths.extend(
        [
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/SFNSMono.ttf",
            "/System/Library/Fonts/Menlo.ttc",
            "/System/Library/Fonts/Monaco.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/System/Library/Fonts/Supplemental/Courier New.ttf",
        ]
        .map(std::path::PathBuf::from),
    );
    paths.retain(|path| path.exists());
    paths
}

/// The accepted characters, as text.
fn accepted_text(accepted: u32) -> String {
    (0..ALPHABET_LEN)
        .filter(|index| accepted & (1 << index) != 0)
        .map(|index| char::from(ALPHABET[index]))
        .collect()
}

/// The judge, the probe's agreement and the cost numbers on this machine's
/// faces, at regular and bold. Reads installed fonts, so ignored by
/// default: `cargo test --profile bench -p kui-text --lib -- --ignored
/// --nocapture the_judge_on_system_faces`.
#[test]
#[ignore = "reads this machine's fonts; run it by name"]
fn the_judge_on_system_faces() {
    let mut report = String::new();
    let mut faces = 0;
    for path in system_fonts() {
        let data = std::fs::read(&path).expect("a readable font");
        let library = bundled().font_data(data).build();
        let mut families: Vec<String> = library
            .db
            .faces()
            .filter(|face| face.style == fontdb::Style::Normal)
            .filter_map(|face| face.families.first().map(|(name, _)| name.clone()))
            .collect();
        families.sort();
        families.dedup();
        for family in families {
            for weight in [FontWeight::Normal, FontWeight::Bold] {
                let style = numeric_style(&family).weight(weight);
                let table = prove_face(&library, &style);
                let judged = judge(&table, &library, &style, 4);
                let proof = table.proof();
                let cost = table.cost();
                let _ = writeln!(
                    report,
                    "{family} {}: accepts {:?} ({}), walk {:?}, probe {:?} ({} strings), face load {:?}, \
                     judged {}, mismatches {}, walker misses {}, fail closed {:?}",
                    weight.to_numeric(),
                    accepted_text(table.accepted),
                    table.accepted.count_ones(),
                    cost.walk,
                    cost.probe,
                    proof.strings,
                    cost.face,
                    judged.compared,
                    judged.mismatches.len(),
                    proof.walker_misses,
                    proof.fail_closed,
                );
                assert_eq!(judged.mismatches, Vec::<String>::new(), "{family}");
                assert_eq!(proof.walker_misses, 0, "{family}: {proof:?}");
                if family == "JetBrainsMono Nerd Font" && weight == FontWeight::Normal {
                    let needed = bits(b"0123456789.");
                    assert_eq!(table.accepted & needed, needed, "the owner's face");
                }
                faces += 1;
            }
        }
    }
    println!("{report}");
    assert!(faces > 0, "no system face read");
}
