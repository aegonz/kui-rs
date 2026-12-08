//! Tests: Basic shaping walks the fallback list Advanced shaping walks
//! (F-713), the third KUI patch in `vendor/cosmic-text` (`KUI-PATCH.md`).
//!
//! `TextStyle::disable_ligatures()` shapes with cosmic-text's Basic path,
//! which maps each character to a glyph of the run's face. A character that
//! face lacks now takes the first face down the fallback list that has it,
//! as under Advanced shaping. Upstream tried one more face only, the generic
//! sans-serif or monospace family's, and only for a named family: with the
//! app's default family as the generic family, that face was the run's own
//! family again, so the character drew as a missing glyph.
//!
//! A tab and a hidden character start no walk: a tab draws as the face's
//! space, and one of harfrust's default-ignorables (a subset of Unicode's)
//! the face lacks is hidden in it with no advance, as harfrust hides it.
//!
//! Basic shaping maps one character at a time, so it still differs where
//! harfrust's normalizer keeps a character the face lacks in the run's face
//! (a missing space character, U+2011, a letter Advanced shaping decomposes:
//! each walks under Basic shaping), on clusters of several characters (a
//! variation selector, a ZWJ emoji sequence, a skin tone, a flag, a keycap:
//! one glyph per character under Basic shaping), and on a default-ignorable
//! character the face has (a soft hyphen draws under Basic shaping).

use cosmic_text::CacheKeyFlags;

use crate::nearest_weight::{PLEX_FAMILY, bundled_only, drawn, face};
#[cfg(target_os = "macos")]
use crate::nearest_weight::{bundled_and_sf_ns, curated, sf_ns};
use crate::{FontLibrary, FontStyle, FontWeight, GlyphKey, TextEngine, TextShaping, TextStyle};

/// IBM Plex Sans as the app's default family over the curated host fonts:
/// the generic sans-serif names Plex, so upstream's one extra face was a
/// Plex face too.
#[cfg(target_os = "macos")]
fn plex_default() -> &'static FontLibrary {
    use crate::library::tests::{PLEX, PLEX_ITALIC};
    static LIBRARY: std::sync::OnceLock<FontLibrary> = std::sync::OnceLock::new();
    LIBRARY.get_or_init(|| {
        FontLibrary::builder()
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .default_family(PLEX_FAMILY)
            .build()
    })
}

/// A ligature-free Plex label draws `⌘`, which Plex lacks, from `.SF NS`
/// (a variable face) at the asked weight, at 400 and at 700, named or as
/// the default family; the rest of the label draws in Plex Regular. At 400,
/// `.SF NS`'s default instance, the final `S` sits where Advanced shaping
/// puts it, so `⌘` takes `.SF NS`'s advance. Without the patch `⌘` is a
/// missing glyph in Plex.
#[cfg(target_os = "macos")]
#[test]
fn a_ligature_free_plex_label_draws_command_from_a_fallback_face() {
    let library = plex_default();
    let mut engine = TextEngine::new(library);
    let plex = face(library, PLEX_FAMILY, fontdb::Style::Normal);
    let sf_ns = sf_ns(library);
    for weight in [FontWeight::Normal, FontWeight::Bold] {
        for style in [
            TextStyle::default().font_family(PLEX_FAMILY),
            TextStyle::default(),
        ] {
            let style = style.weight(weight).disable_ligatures();
            assert_eq!(style.shape.shaping, TextShaping::Basic);
            let glyphs = drawn(library, &mut engine, "Save \u{2318}S", &style);
            let faces: Vec<_> = glyphs.iter().map(|(id, _)| *id).collect();
            assert_eq!(
                faces,
                [plex, plex, plex, plex, plex, sf_ns, plex],
                "{style:?}"
            );
            for (_, key) in &glyphs {
                assert_ne!(key.glyph_id(), 0, "{style:?}: {key:?}");
            }
            assert_eq!(glyphs[5].1.weight(), weight.to_numeric(), "{style:?}");
            if weight == FontWeight::Normal {
                assert_eq!(
                    last_glyph(&mut engine, "Save \u{2318}S", style, TextShaping::Basic),
                    last_glyph(&mut engine, "Save \u{2318}S", style, TextShaping::Advanced),
                    "{style:?}"
                );
            }
        }
    }
}

/// Each glyph's face, whether it is the missing glyph, and its flags (a
/// fake italic), for `text` in `style` under `shaping`.
fn faces_under(
    library: &FontLibrary,
    engine: &mut TextEngine,
    text: &str,
    style: TextStyle,
    shaping: TextShaping,
) -> Vec<(fontdb::ID, bool, CacheKeyFlags)> {
    let style = style.shaping(shaping);
    (drawn(library, engine, text, &style).into_iter())
        .map(|(id, key)| (id, key.glyph_id() == 0, key.flags()))
        .collect()
}

/// [`faces_under`] without the flags.
fn missing_under(
    library: &FontLibrary,
    engine: &mut TextEngine,
    text: &str,
    style: TextStyle,
    shaping: TextShaping,
) -> Vec<(fontdb::ID, bool)> {
    (faces_under(library, engine, text, style, shaping).into_iter())
        .map(|(id, missing, _)| (id, missing))
        .collect()
}

/// The last glyph of `text` in `style` under `shaping`: its key and where
/// it is drawn.
fn last_glyph(
    engine: &mut TextEngine,
    text: &str,
    style: TextStyle,
    shaping: TextShaping,
) -> (GlyphKey, [i32; 2]) {
    let shaped = engine.shape_style(text, &style.shaping(shaping), None, 1.0);
    (shaped.glyph_runs().iter())
        .flat_map(|run| run.located())
        .last()
        .expect("a glyph")
}

/// Basic shaping draws each character in the face Advanced shaping draws
/// it in, with the same flags: the family's, a common family's (`⌘`, `⌥`),
/// an emoji's, a script family's (kana, Hangul, Armenian, the Hangul filler
/// harfrust keeps as a glyph: without the run's scripts the walk would take
/// them from a common family, Arial Unicode MS), two faces in one word (`⌘`
/// from `.SF NS`, `⟳` from Apple Symbols, in the walk's last stage), the
/// family's for a tab and a word joiner, an upright fallback face faked
/// italic for an italic style, and in a library with no face for a
/// character, the missing glyph in the family's face under both. The
/// strings have one glyph per character under either shaping; where Basic
/// shaping still differs (see the module doc) is not compared.
#[test]
fn basic_shaping_draws_each_character_in_advanced_shapings_face() {
    let texts = [
        "Save \u{2318}S",
        "Undo \u{2325}\u{2318}Z",
        "Done \u{1F44D}",
        "Title \u{3042}\u{3044}",
        "\u{D55C}\u{AE00} \u{0531}\u{0532}",
        "Tab\there",
        "Word\u{2060}joiner",
        "a\u{3164}b",
        "\u{2318}\u{27F3}",
    ];
    let bundled = bundled_only();
    #[cfg(not(target_os = "macos"))]
    let libraries = [&bundled];
    #[cfg(target_os = "macos")]
    let with_sf_ns = bundled_and_sf_ns();
    #[cfg(target_os = "macos")]
    let libraries = [&bundled, &with_sf_ns, curated(), plex_default()];
    for library in libraries {
        let mut engine = TextEngine::new(library);
        for family in [None, Some(PLEX_FAMILY)] {
            for weight in [FontWeight::Normal, FontWeight::Bold] {
                for font_style in [FontStyle::Normal, FontStyle::Italic] {
                    let mut style = TextStyle::default().weight(weight).style(font_style);
                    if let Some(family) = family {
                        style = style.font_family(family);
                    }
                    for text in texts {
                        let basic =
                            faces_under(library, &mut engine, text, style, TextShaping::Basic);
                        let advanced =
                            faces_under(library, &mut engine, text, style, TextShaping::Advanced);
                        assert_eq!(basic, advanced, "{text:?} in {style:?}");
                    }
                }
            }
        }
    }
}

/// An italic Plex `⌘` falls back to the upright `.SF NS`, the only face
/// with it, and is faked italic as under Advanced shaping.
#[cfg(target_os = "macos")]
#[test]
fn an_italic_fallback_character_is_faked_italic() {
    let library = bundled_and_sf_ns();
    let mut engine = TextEngine::new(&library);
    let plex_italic = face(&library, PLEX_FAMILY, fontdb::Style::Italic);
    let style = TextStyle::default()
        .font_family(PLEX_FAMILY)
        .italic()
        .disable_ligatures();
    let glyphs = faces_under(
        &library,
        &mut engine,
        "S\u{2318}",
        style,
        TextShaping::Basic,
    );
    assert_eq!(glyphs[0].0, plex_italic);
    assert!(!glyphs[0].2.contains(CacheKeyFlags::FAKE_ITALIC));
    assert_eq!(glyphs[1].0, sf_ns(&library));
    assert!(!glyphs[1].1);
    assert!(glyphs[1].2.contains(CacheKeyFlags::FAKE_ITALIC));
}

/// What Advanced shaping never reports missing starts no walk under Basic
/// shaping either. A tab draws as the family's space and stops where it
/// stops under Advanced shaping; a default-ignorable character the family
/// lacks is hidden in the family's face and takes no room; with `⌘`, which
/// walks to `.SF NS`, its variation selector stays hidden in the family's
/// face. Without that, each walked the list and drew from another face or
/// as the missing glyph.
#[cfg(target_os = "macos")]
#[test]
fn a_tab_and_a_hidden_character_start_no_walk() {
    let library = plex_default();
    let mut engine = TextEngine::new(library);
    let plex = face(library, PLEX_FAMILY, fontdb::Style::Normal);
    let style = TextStyle::default()
        .font_family(PLEX_FAMILY)
        .disable_ligatures();
    let hidden = ["a\u{200E}b", "a\u{2060}b", "a\u{FEFF}b"];
    for text in std::iter::once("a\tb").chain(hidden) {
        let glyphs = missing_under(library, &mut engine, text, style, TextShaping::Basic);
        assert_eq!(glyphs, [(plex, false); 3], "{text:?}");
    }
    let ab = last_glyph(&mut engine, "ab", style, TextShaping::Basic);
    for text in hidden {
        let b = last_glyph(&mut engine, text, style, TextShaping::Basic);
        assert_eq!(b, ab, "{text:?}");
    }
    assert_eq!(
        last_glyph(&mut engine, "a\tb", style, TextShaping::Basic),
        last_glyph(&mut engine, "a\tb", style, TextShaping::Advanced),
    );
    let glyphs = missing_under(
        library,
        &mut engine,
        "\u{2318}\u{FE0F}",
        style,
        TextShaping::Basic,
    );
    assert_eq!(glyphs, [(sf_ns(library), false), (plex, false)]);
}

/// The bundled-only library has no face with `⌘`: Basic shaping walks every
/// face and leaves the missing glyph in the family's face, as before.
#[test]
fn a_character_no_face_has_stays_missing_in_the_familys_face() {
    let library = bundled_only();
    let mut engine = TextEngine::new(&library);
    let plex = face(&library, PLEX_FAMILY, fontdb::Style::Normal);
    let style = TextStyle::default()
        .font_family(PLEX_FAMILY)
        .disable_ligatures();
    let glyphs = missing_under(
        &library,
        &mut engine,
        "S\u{2318}",
        style,
        TextShaping::Basic,
    );
    assert_eq!(glyphs, [(plex, false), (plex, true)]);
}
