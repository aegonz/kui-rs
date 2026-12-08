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

use crate::nearest_weight::{PLEX_FAMILY, bundled_only, drawn, face};
#[cfg(target_os = "macos")]
use crate::nearest_weight::{curated, sf_ns};
use crate::{FontLibrary, FontWeight, TextEngine, TextShaping, TextStyle};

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
/// at the asked weight, at 400 and at 700, named or as the default family;
/// the rest of the label draws in Plex Regular. Without the patch `⌘` is a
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
            let at = weight.to_numeric();
            for (_, key) in &glyphs {
                assert_ne!(key.glyph_id(), 0, "{style:?}: {key:?}");
                assert_eq!(key.weight(), at, "{style:?}: {key:?}");
            }
        }
    }
}

/// Each glyph's face, and whether it is the missing glyph, for `text` in
/// `style` under `shaping`.
fn faces_under(
    library: &FontLibrary,
    engine: &mut TextEngine,
    text: &str,
    style: TextStyle,
    shaping: TextShaping,
) -> Vec<(fontdb::ID, bool)> {
    let style = style.shaping(shaping);
    (drawn(library, engine, text, &style).into_iter())
        .map(|(id, key)| (id, key.glyph_id() == 0))
        .collect()
}

/// Basic shaping draws each character in the face Advanced shaping draws
/// it in: the family's, a common family's (`⌘`, `⌥`), an emoji's, a script
/// family's (kana, Hangul, Armenian: without the run's scripts the walk
/// would take them from a common family, Arial Unicode MS), and in a
/// library with no face for a character, the missing glyph in the family's
/// face under both. The strings have one glyph per character under either
/// shaping.
#[test]
fn basic_shaping_draws_each_character_in_advanced_shapings_face() {
    let texts = [
        "Save \u{2318}S",
        "Undo \u{2325}\u{2318}Z",
        "Done \u{1F44D}",
        "Title \u{3042}\u{3044}",
        "\u{D55C}\u{AE00} \u{0531}\u{0532}",
    ];
    let bundled = bundled_only();
    #[cfg(not(target_os = "macos"))]
    let libraries = [&bundled];
    #[cfg(target_os = "macos")]
    let libraries = [&bundled, curated(), plex_default()];
    for library in libraries {
        let mut engine = TextEngine::new(library);
        for family in [None, Some(PLEX_FAMILY)] {
            for weight in [FontWeight::Normal, FontWeight::Bold] {
                let mut style = TextStyle::default().weight(weight);
                if let Some(family) = family {
                    style = style.font_family(family);
                }
                for text in texts {
                    let basic = faces_under(library, &mut engine, text, style, TextShaping::Basic);
                    let advanced =
                        faces_under(library, &mut engine, text, style, TextShaping::Advanced);
                    assert_eq!(basic, advanced, "{text:?} in {style:?}");
                }
            }
        }
    }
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
    let glyphs = faces_under(
        &library,
        &mut engine,
        "S\u{2318}",
        style,
        TextShaping::Basic,
    );
    assert_eq!(glyphs, [(plex, false), (plex, true)]);
}
