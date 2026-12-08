//! Tests: a family's nearest weight beats a fallback family (CSS Fonts 4
//! §5.2), the second KUI patch in `vendor/cosmic-text` (`KUI-PATCH.md`,
//! F-688).
//!
//! A style asks its family at a weight no face of the family has and no
//! `wght` axis of its faces covers: Tuffy, whose one face is 500, at 400;
//! IBM Plex Sans, bundled as Regular and Italic (both 400), at bold. The
//! family's nearest face draws the text, as CSS does (and, we infer,
//! AppKit, which does not synthesize bold), and not the first family on the
//! fallback list (`.SF NS` on macOS). A character the family lacks still
//! falls back, at the weight the style asked for.
//!
//! Without the patch the macOS cases draw in `.SF NS`. A library with no
//! fallback family on its list (the bundled-only arm) drew the family
//! before the patch too, through cosmic-text's last pass over every face.
//!
//! A glyph's key carries the weight its face draws (F-712): a static face's
//! own (Tuffy's 500, Plex's 400) whatever was asked, a variable face's
//! (`.SF NS`) the asked weight.

use cosmic_text::CacheKeyFlags;
use kui_types::FramePath;

use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled};
use crate::{
    FontFamily, FontLibrary, FontMatchScans, FontSpec, FontStyle, FontWeight, GlyphKey, TextEngine,
    TextStyle,
};

const TUFFY_FAMILY: &str = "Tuffy";
pub(crate) const PLEX_FAMILY: &str = "IBM Plex Sans";

/// The library's faces whose family names include `family`.
fn faces_of(library: &FontLibrary, family: &str) -> Vec<fontdb::ID> {
    library
        .db
        .faces()
        .filter(|face| face.families.iter().any(|(name, _)| name == family))
        .map(|face| face.id)
        .collect()
}

/// `family`'s one face in `style`, upright or italic.
pub(crate) fn face(library: &FontLibrary, family: &str, style: fontdb::Style) -> fontdb::ID {
    let faces: Vec<_> = faces_of(library, family)
        .into_iter()
        .filter(|id| library.db.face(*id).is_some_and(|face| face.style == style))
        .collect();
    assert_eq!(faces.len(), 1, "{family} {style:?}: {faces:?}");
    faces[0]
}

/// Each glyph of `text` in `style`: the face it draws in and its key.
pub(crate) fn drawn(
    library: &FontLibrary,
    engine: &mut TextEngine,
    text: &str,
    style: &TextStyle,
) -> Vec<(fontdb::ID, GlyphKey)> {
    let (table, _) = library.face_table();
    let shaped = engine.shape_style(text, style, None, 1.0);
    let drawn: Vec<_> = (shaped.glyph_runs().iter())
        .flat_map(|run| run.located())
        .map(|(key, _)| (table.id_of(key.face_index()).expect("a library face"), key))
        .collect();
    assert!(!drawn.is_empty(), "{text:?} drew nothing");
    drawn
}

/// Asserts every glyph of `text` in `style` draws in `face` with keys at
/// `weight`, the weight the face draws.
fn assert_draws_in(
    library: &FontLibrary,
    engine: &mut TextEngine,
    text: &str,
    style: &TextStyle,
    face: fontdb::ID,
    weight: u16,
) {
    let name = |id: fontdb::ID| {
        library
            .db
            .face(id)
            .map_or_else(String::new, |face| face.post_script_name.clone())
    };
    for (id, key) in drawn(library, engine, text, style) {
        assert_eq!(
            (name(id), key.weight()),
            (name(face), weight),
            "{text:?} in {style:?}"
        );
    }
}

/// The bundled faces alone: no host font, no fallback family.
pub(crate) fn bundled_only() -> FontLibrary {
    bundled()
        .font_data(TUFFY)
        .font_data(PLEX)
        .font_data(PLEX_ITALIC)
        .default_family(TUFFY_FAMILY)
        .build()
}

/// The bundled faces and the system UI face's file (`.SF NS`, first on
/// cosmic-text's macOS fallback list), no other host font.
#[cfg(target_os = "macos")]
pub(crate) fn bundled_and_sf_ns() -> FontLibrary {
    let sf_ns = std::fs::read("/System/Library/Fonts/SFNS.ttf").expect("the system UI face");
    bundled()
        .font_data(TUFFY)
        .font_data(PLEX)
        .font_data(PLEX_ITALIC)
        .font_data(sf_ns)
        .default_family(PLEX_FAMILY)
        .build()
}

/// The bundled faces over the curated host fonts (the default
/// [`crate::SystemFonts::Curated`]): what an app that bundles them gets.
#[cfg(target_os = "macos")]
pub(crate) fn curated() -> &'static FontLibrary {
    static LIBRARY: std::sync::OnceLock<FontLibrary> = std::sync::OnceLock::new();
    LIBRARY.get_or_init(|| {
        FontLibrary::builder()
            .font_data(TUFFY)
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .build()
    })
}

/// The system UI face, upright: one variable face of the family `.SF NS`.
#[cfg(target_os = "macos")]
pub(crate) fn sf_ns(library: &FontLibrary) -> fontdb::ID {
    face(library, ".SF NS", fontdb::Style::Normal)
}

const SAMPLE: &str = "Sphinx of black quartz";

/// With no fallback family in the library, cosmic-text's last pass found
/// the family before the patch, and the patch's own pass finds it now: the
/// family draws at every weight either way. A control for the macOS cases,
/// which differ only by `.SF NS` being in the library.
#[test]
fn a_bundled_only_library_draws_the_family_at_every_weight() {
    let library = bundled_only();
    let mut engine = TextEngine::new(&library);
    let tuffy = face(&library, TUFFY_FAMILY, fontdb::Style::Normal);
    let plex = face(&library, PLEX_FAMILY, fontdb::Style::Normal);
    let plex_italic = face(&library, PLEX_FAMILY, fontdb::Style::Italic);
    for weight in [
        FontWeight::Thin,
        FontWeight::Normal,
        FontWeight::Medium,
        FontWeight::Bold,
        FontWeight::Black,
    ] {
        let style = TextStyle::default().weight(weight);
        assert_draws_in(&library, &mut engine, SAMPLE, &style, tuffy, 500);
        let style = style.font_family(TUFFY_FAMILY);
        assert_draws_in(&library, &mut engine, SAMPLE, &style, tuffy, 500);
        let style = style.font_family(PLEX_FAMILY);
        assert_draws_in(&library, &mut engine, SAMPLE, &style, plex, 400);
        let style = style.italic();
        assert_draws_in(&library, &mut engine, SAMPLE, &style, plex_italic, 400);
    }
}

/// Tuffy asked at 400 draws Tuffy's one face (500), in a library that holds
/// `.SF NS` as a file and in the curated host fonts; so do 700 and 100,
/// every one keyed at 500. Without the patch the text draws in `.SF NS`.
#[cfg(target_os = "macos")]
#[test]
fn tuffy_at_400_draws_tuffy_beside_sf_ns() {
    let files = bundled_and_sf_ns();
    for library in [&files, curated()] {
        let mut engine = TextEngine::new(library);
        let tuffy = face(library, TUFFY_FAMILY, fontdb::Style::Normal);
        for weight in [
            FontWeight::Normal,
            FontWeight::Medium,
            FontWeight::Bold,
            FontWeight::Thin,
        ] {
            let style = TextStyle::default()
                .font_family(TUFFY_FAMILY)
                .weight(weight);
            assert_draws_in(library, &mut engine, SAMPLE, &style, tuffy, 500);
        }
    }
}

/// IBM Plex Sans, bundled as Regular and Italic, asked at bold draws Plex
/// Regular (Italic for bold italic, its own slant), keyed at 400, not
/// `.SF NS` at 700: named, and as the default family a style with no
/// family resolves to (the generic sans-serif, which takes the same path).
#[cfg(target_os = "macos")]
#[test]
fn plex_at_bold_draws_plex_regular_not_sf_ns_bold() {
    let files = bundled_and_sf_ns();
    let named = TextStyle::default().font_family(PLEX_FAMILY).bold();
    // `bundled_and_sf_ns` makes Plex the default family; the curated
    // library has none.
    for (library, bold) in [
        (&files, named),
        (&files, TextStyle::default().bold()),
        (curated(), named),
    ] {
        let mut engine = TextEngine::new(library);
        let plex = face(library, PLEX_FAMILY, fontdb::Style::Normal);
        let plex_italic = face(library, PLEX_FAMILY, fontdb::Style::Italic);
        assert_draws_in(library, &mut engine, SAMPLE, &bold, plex, 400);
        assert_draws_in(
            library,
            &mut engine,
            SAMPLE,
            &bold.italic(),
            plex_italic,
            400,
        );
        for (_, key) in drawn(library, &mut engine, SAMPLE, &bold.italic()) {
            assert!(
                !key.flags().contains(CacheKeyFlags::FAKE_ITALIC),
                "Plex Italic is a real italic: {key:?}"
            );
        }
    }
}

/// A character Plex lacks (`⌘`) in a bold Plex label still falls back to
/// `.SF NS`, instanced at the asked 700 (at 400 in a regular label), while
/// the rest of the label draws in Plex Regular, keyed at its 400.
#[cfg(target_os = "macos")]
#[test]
fn a_glyph_the_family_lacks_falls_back_at_the_asked_weight() {
    let library = curated();
    let mut engine = TextEngine::new(library);
    let plex = face(library, PLEX_FAMILY, fontdb::Style::Normal);
    let sf_ns = sf_ns(library);
    for weight in [FontWeight::Bold, FontWeight::Normal] {
        let style = TextStyle::default().font_family(PLEX_FAMILY).weight(weight);
        let glyphs = drawn(library, &mut engine, "Save \u{2318}S", &style);
        let faces: Vec<_> = glyphs.iter().map(|(id, _)| *id).collect();
        let at = weight.to_numeric();
        assert_eq!(
            faces,
            [plex, plex, plex, plex, plex, sf_ns, plex],
            "{weight:?}"
        );
        let weights: Vec<_> = glyphs.iter().map(|(_, key)| key.weight()).collect();
        assert_eq!(weights, [400, 400, 400, 400, 400, at, 400], "{weight:?}");
    }
}

/// Prewarm resolves a style's face as a shape does, so the face it reports
/// (the one numeric tables and decoration metrics are read from) is the
/// face the style's text draws in.
#[cfg(target_os = "macos")]
#[test]
fn the_prewarm_face_is_the_shaped_face() {
    let library = curated();
    let tuffy = FontFamily::intern(TUFFY_FAMILY);
    let plex = FontFamily::intern(PLEX_FAMILY);
    let specs = [
        FontSpec::new(Some(tuffy), FontWeight::Normal),
        FontSpec::new(Some(tuffy), FontWeight::Bold),
        FontSpec::new(Some(plex), FontWeight::Bold),
        FontSpec {
            style: FontStyle::Italic,
            ..FontSpec::new(Some(plex), FontWeight::SemiBold)
        },
        FontSpec::new(Some(FontFamily::intern("No Such Family")), FontWeight::Bold),
    ];
    let mut engine = TextEngine::new(library);
    let report = engine.prewarm(&specs);
    let mut shaper = TextEngine::new(library);
    for (spec, style) in specs.iter().zip(&report.styles) {
        let prewarmed = style.face.expect("a face");
        let glyphs = drawn(library, &mut shaper, SAMPLE, &spec.text_style());
        for (id, key) in glyphs {
            assert_eq!(
                (prewarmed.id, prewarmed.weight.0),
                (id, key.weight()),
                "{spec:?}"
            );
        }
    }
    let faces: Vec<_> = report.styles.iter().map(|style| style.face).collect();
    let tuffy_face = face(library, TUFFY_FAMILY, fontdb::Style::Normal);
    let plex_italic = face(library, PLEX_FAMILY, fontdb::Style::Italic);
    let ids: Vec<_> = faces.iter().map(|face| face.map(|face| face.id)).collect();
    assert_eq!(
        ids,
        [
            Some(tuffy_face),
            Some(tuffy_face),
            Some(face(library, PLEX_FAMILY, fontdb::Style::Normal)),
            Some(plex_italic),
            Some(sf_ns(library)),
        ],
        "each family's own face; a missing family's fallback"
    );
}

/// A face at the asked weight, or a variable face whose axis covers it,
/// still wins as before: Plex Regular and Italic at 400, Tuffy at 500, and
/// `.SF NS` instanced at 300 and 700. Here the CSS face is the same face;
/// `an_exact_weight_wins_before_style_as_before` is the case where they
/// differ.
#[cfg(target_os = "macos")]
#[test]
fn exact_and_variable_faces_are_unchanged() {
    let library = curated();
    let mut engine = TextEngine::new(library);
    let plex = TextStyle::default().font_family(PLEX_FAMILY);
    let cases = [
        (plex, face(library, PLEX_FAMILY, fontdb::Style::Normal), 400),
        (
            plex.italic(),
            face(library, PLEX_FAMILY, fontdb::Style::Italic),
            400,
        ),
        (
            plex.font_family(TUFFY_FAMILY).weight(FontWeight::Medium),
            face(library, TUFFY_FAMILY, fontdb::Style::Normal),
            500,
        ),
        (
            plex.font_family(".SF NS").weight(FontWeight::Light),
            sf_ns(library),
            300,
        ),
        (plex.font_family(".SF NS").bold(), sf_ns(library), 700),
    ];
    for (style, face, weight) in cases {
        assert_draws_in(library, &mut engine, SAMPLE, &style, face, weight);
    }
}

/// The first pass takes a face at the asked weight before it matches style,
/// where CSS matches stretch, then style, then weight; the patch's CSS order
/// applies only when no face of the family has the weight. macOS's Didot
/// ships Regular, Italic and Bold, no Bold Italic: bold italic draws Didot
/// Bold with a synthetic slant, where fontdb's CSS query picks Didot Italic.
/// This pins today's pick until KUI synthesizes bold (F-306); F-714 holds
/// the order question. No bundled or curated family has that set of faces
/// (Arial and Menlo ship all four), so the test loads Didot's file.
#[cfg(target_os = "macos")]
#[test]
fn an_exact_weight_wins_before_style_as_before() {
    let didot =
        std::fs::read("/System/Library/Fonts/Supplemental/Didot.ttc").expect("Didot (macOS)");
    let library = bundled().font_data(didot).build();
    let didot_face = |style: fontdb::Style, weight: u16| {
        let faces: Vec<_> = faces_of(&library, "Didot")
            .into_iter()
            .filter(|id| {
                library
                    .db
                    .face(*id)
                    .is_some_and(|face| face.style == style && face.weight.0 == weight)
            })
            .collect();
        assert_eq!(faces.len(), 1, "Didot {style:?} {weight}: {faces:?}");
        faces[0]
    };
    let bold = didot_face(fontdb::Style::Normal, 700);
    let italic = didot_face(fontdb::Style::Italic, 400);
    assert_eq!(
        faces_of(&library, "Didot").len(),
        3,
        "Regular, Italic, Bold"
    );
    let css = library.db.query(&fontdb::Query {
        families: &[fontdb::Family::Name("Didot")],
        weight: fontdb::Weight::BOLD,
        stretch: fontdb::Stretch::Normal,
        style: fontdb::Style::Italic,
    });
    assert_eq!(css, Some(italic), "CSS matches style before weight");

    let mut engine = TextEngine::new(&library);
    let style = TextStyle::default().font_family("Didot").bold().italic();
    assert_draws_in(&library, &mut engine, SAMPLE, &style, bold, 700);
    for (_, key) in drawn(&library, &mut engine, SAMPLE, &style) {
        assert!(
            key.flags().contains(CacheKeyFlags::FAKE_ITALIC),
            "Didot Bold is upright, slanted for italic: {key:?}"
        );
    }
}

/// A family no face names falls back as before the patch: to `.SF NS` at
/// the asked weight in the curated host fonts, reported once by name. In a
/// bundled-only library, whose fallback list names no face it holds,
/// cosmic-text's last pass takes the face nearest the asked weight of all
/// (not the default family): Plex Regular at 400, Tuffy (500) at 700, each
/// keyed at its own weight.
#[test]
fn a_family_no_font_has_falls_back_as_before() {
    let missing = TextStyle::default().font_family("No Such Family");
    let library = bundled_only();
    let mut engine = TextEngine::new(&library);
    let tuffy = face(&library, TUFFY_FAMILY, fontdb::Style::Normal);
    let plex = face(&library, PLEX_FAMILY, fontdb::Style::Normal);
    for (weight, nearest, own) in [
        (FontWeight::Normal, plex, 400),
        (FontWeight::Bold, tuffy, 500),
    ] {
        let style = missing.weight(weight);
        assert_draws_in(&library, &mut engine, SAMPLE, &style, nearest, own);
    }
    #[cfg(target_os = "macos")]
    {
        let library = curated();
        let mut engine = TextEngine::new(library);
        for weight in [FontWeight::Normal, FontWeight::Bold] {
            let style = missing.weight(weight);
            let at = weight.to_numeric();
            assert_draws_in(library, &mut engine, SAMPLE, &style, sf_ns(library), at);
        }
        let family = FontFamily::intern("No Such Family");
        assert!(engine.missing_families().any(|named| named == family));
        let fallback = engine.fallback_face(family).expect("named by a shape");
        assert!(
            library
                .db
                .face(sf_ns(library))
                .is_some_and(|face| face.families.iter().any(|(name, _)| name == fallback)),
            "{fallback}"
        );
    }
}

/// The patch reads the match list cosmic-text built for the style, so a
/// style still scans the font database once on the UI thread, whether its
/// family has the asked weight or not, and a declared one never.
#[test]
fn ui_thread_scans_are_unchanged() {
    let library = bundled_only();
    let tuffy_400 = TextStyle::default().font_family(TUFFY_FAMILY);
    let plex_bold = TextStyle::default().font_family(PLEX_FAMILY).bold();
    let plex_400 = TextStyle::default().font_family(PLEX_FAMILY);
    let mut engine = TextEngine::new(&library);
    let mut declared = TextEngine::new(&library);
    let _ = declared.prewarm(&[FontSpec::of(&tuffy_400), FontSpec::of(&plex_bold)]);
    let _ui = FramePath::Ui.enter();
    for style in [tuffy_400, plex_bold, plex_400] {
        let before = FontMatchScans::this_thread();
        let _ = engine.shape_style("one", &style, None, 1.0);
        let _ = engine.shape_style("two", &style, None, 2.0);
        assert_eq!(
            FontMatchScans::this_thread().since(before).ui_thread,
            1,
            "{style:?}"
        );
    }
    let before = FontMatchScans::this_thread();
    for style in [tuffy_400, plex_bold] {
        let _ = declared.shape_style("three", &style, None, 1.0);
    }
    assert_eq!(
        FontMatchScans::this_thread().since(before),
        FontMatchScans::ZERO,
        "declared styles scan nothing in the frame"
    );
}
