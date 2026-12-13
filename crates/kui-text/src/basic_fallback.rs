//! Tests: Basic shaping walks the fallback list Advanced shaping walks
//! (F-713), the third KUI patch in `vendor/cosmic-text` (`KUI-PATCH.md`),
//! and draws what Advanced shaping draws where one character is one glyph
//! (F-740), the fifth.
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
//! Nor does a space character or U+2011 the face lacks (F-740), when the
//! face has its stand-in's glyph: it takes harfrust's stand-in, the face's
//! space glyph at harfrust's width for that space, or U+2010's glyph;
//! without the stand-in's glyph it walks, as under Advanced shaping.
//! Advances, ascent and descent are read at the instance the face was
//! opened at, as Advanced shaping reads them: a bold label in a variable
//! face drew 700 outlines on 400 advances.
//!
//! Basic shaping maps one character at a time, so it still differs where
//! harfrust's normalizer decomposes a character the face lacks into ones it
//! has (a letter into a base and a mark, a singleton such as KELVIN SIGN
//! into `K`: the character walks under Basic shaping, but for EN QUAD and EM
//! QUAD), on clusters of several characters (a variation selector, a ZWJ
//! emoji sequence, a skin tone, a flag, a keycap: one glyph per character
//! under Basic shaping), on a default-ignorable character the face has (a
//! soft hyphen draws under Basic shaping), on a combining mark alone
//! (harfrust zeroes its advance), on a mirrored character in a right-to-left
//! run, on kerning and every other GSUB or GPOS feature, on AAT `trak`
//! tracking (harfrust adds a face's track-0 value at its 12 pt fallback
//! size when the face has `trak` and `STAT`) and `morx`/`kerx`, and on a
//! variable face with no `HVAR` table (Skia, `.ThonburiUI`), whose
//! advances Basic shaping reads at the default instance.
//!
//! The stand-in and instance checks need the system's faces (`.SF NS`,
//! Apple SD Gothic Neo), so they run on macOS only. Not compared: a face
//! that varies its ascent or descent with weight (none compared does, so
//! ascent and descent at an instance are equal by construction, the same
//! reading, not by test), a stand-in whose width reads a glyph's advance
//! at a variable face's other instances, and a weight asked past an axis
//! end.

use cosmic_text::{Attrs, AttrsList, CacheKeyFlags, Family, ShapeLine, Shaping, Weight};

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
/// the default family; the rest of the label draws in Plex Regular. At both
/// weights the final `S` sits where Advanced shaping puts it, so `⌘` takes
/// `.SF NS`'s advance at the asked weight (F-740: at 700 Basic shaping read
/// the default instance's, 400's). Without the patch `⌘` is a missing glyph
/// in Plex.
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
            assert_eq!(
                last_glyph(&mut engine, "Save \u{2318}S", style, TextShaping::Basic),
                last_glyph(&mut engine, "Save \u{2318}S", style, TextShaping::Advanced),
                "{style:?}"
            );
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
/// an emoji's, a script family's (kana, Hangul, Armenian, the Hangul fillers
/// harfrust keeps as glyphs: without the run's scripts the walk would take
/// them from a common family, Arial Unicode MS), two faces in one word (`⌘`
/// from `.SF NS`, `⟳` from Apple Symbols, in the walk's last stage), the
/// family's for a tab, a word joiner, a space character and U+2011 (F-740:
/// walked where the family lacks them; the families here have U+2011, so
/// its stand-in is compared by
/// `a_missing_space_character_takes_the_faces_space_under_both_shapings`),
/// an upright fallback
/// face faked italic for an italic style, and in a library with no face for a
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
        "a\u{FFA0}b",
        "\u{2318}\u{27F3}",
        "10\u{00A0}kg",
        "a\u{2009}b\u{202F}c\u{3000}d",
        "e\u{2011}mail",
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

/// A tab and a hidden character start no walk under Basic shaping, as under
/// Advanced shaping. A tab draws as the family's space and stops where it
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

/// Each glyph of `text` in `family` at `weight` under `shaping`, as
/// cosmic-text shapes it: its face, glyph, advance in ems, ascent and
/// descent.
fn shaped(
    fonts: &mut cosmic_text::FontSystem,
    text: &str,
    family: &str,
    weight: u16,
    shaping: Shaping,
) -> Vec<(fontdb::ID, u16, f32, f32, f32)> {
    let attrs = Attrs::new()
        .family(Family::Name(family))
        .weight(Weight(weight));
    let line = ShapeLine::new(fonts, text, &AttrsList::new(&attrs), shaping, 8);
    (line.spans.iter())
        .flat_map(|span| &span.words)
        .flat_map(|word| &word.glyphs)
        .map(|glyph| {
            let advance = glyph.x_advance;
            (
                glyph.font_id,
                glyph.glyph_id,
                advance,
                glyph.ascent,
                glyph.descent,
            )
        })
        .collect()
}

/// Whether `family`'s face at `weight` maps `c` itself.
fn maps(fonts: &mut cosmic_text::FontSystem, family: &str, weight: u16, c: char) -> bool {
    let id = shaped(fonts, "a", family, weight, Shaping::Advanced)[0].0;
    let font = fonts
        .get_font(id, Weight(weight))
        .expect("the family's face");
    font.as_swash().charmap().map(c) != 0
}

/// The families compared, each in a library that holds it: Tuffy (one
/// face, 500, 2048 units per em; it lacks U+00A0 and EN QUAD but has EM
/// SPACE, which EM QUAD decomposes to) and IBM Plex Sans (400), static
/// faces; on macOS `.SF NS`, a variable face (`wght` 1-1000, `HVAR`), and
/// Apple SD Gothic Neo (nine static faces, 1000 units per em: it lacks
/// U+2011 but has U+2010, and SIX-PER-EM SPACE's width rounds, 167 where
/// 1000 / 6 truncates to 166).
fn families() -> Vec<(FontLibrary, &'static str)> {
    let mut families = vec![(bundled_only(), "Tuffy"), (bundled_only(), PLEX_FAMILY)];
    #[cfg(target_os = "macos")]
    {
        families.push((bundled_and_sf_ns(), ".SF NS"));
        families.push((curated().clone(), "Apple SD Gothic Neo"));
    }
    families
}

/// The weights each family is asked at: every named weight and two between.
const WEIGHTS: [u16; 11] = [100, 200, 300, 350, 400, 500, 600, 650, 700, 800, 900];

/// Words no family compared kerns or substitutes under Advanced shaping:
/// each glyph takes the advance it takes alone (checked).
const KERN_FREE: [&str; 2] = ["minimum", "MINIMUM"];

/// Each printable ASCII character, shaped alone (no kerning can apply), and
/// each of [`KERN_FREE`]'s words draw the same glyphs with the same
/// advances, ascent and descent under Basic shaping as under Advanced
/// shaping, at every weight: a variable face's at the weight asked (F-740:
/// Basic shaping read the default instance's, so a bold `.SF NS` label
/// drew 700 outlines on 400 advances), and a static face's too (Basic
/// shaping multiplied by the reciprocal of the units per em where Advanced
/// shaping divides by them, a bit off). The control: in `.SF NS` most
/// characters' advances at 700 differ from 400's. `.SF NS` has `trak` and
/// `STAT`, which Basic shaping does not read; it passes because its 12 pt
/// track-0 value is 0.
#[test]
fn basic_shaping_reads_advances_at_the_faces_instance() {
    let characters: Vec<String> = ('!'..='~').map(String::from).collect();
    for (library, family) in families() {
        let mut fonts = library.font_system();
        for weight in WEIGHTS {
            for text in characters.iter().map(String::as_str).chain(KERN_FREE) {
                let basic = shaped(&mut fonts, text, family, weight, Shaping::Basic);
                let advanced = shaped(&mut fonts, text, family, weight, Shaping::Advanced);
                assert_eq!(basic, advanced, "{family} {weight}: {text:?}");
            }
            for word in KERN_FREE {
                let alone: Vec<_> = (word.chars())
                    .map(|c| {
                        shaped(
                            &mut fonts,
                            &String::from(c),
                            family,
                            weight,
                            Shaping::Advanced,
                        )
                    })
                    .collect();
                let whole = shaped(&mut fonts, word, family, weight, Shaping::Advanced);
                assert_eq!(whole, alone.concat(), "{family} {weight}: {word:?} kerns");
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut fonts = bundled_and_sf_ns().font_system();
        let advance = |fonts: &mut cosmic_text::FontSystem, text: &str, weight| {
            shaped(fonts, text, ".SF NS", weight, Shaping::Advanced)[0].2
        };
        let varied = (characters.iter())
            .filter(|text| advance(&mut fonts, text, 700) != advance(&mut fonts, text, 400))
            .count();
        assert!(
            varied * 2 > characters.len(),
            "{varied} of {}",
            characters.len()
        );
    }
}

/// The space characters harfrust gives a stand-in when the face lacks them
/// (its `space_fallback` set), and U+2011, which takes U+2010's glyph.
const STAND_INS: [char; 16] = [
    '\u{00A0}', '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}', '\u{2006}',
    '\u{2007}', '\u{2008}', '\u{2009}', '\u{200A}', '\u{202F}', '\u{205F}', '\u{3000}', '\u{2011}',
];

/// A space character or U+2011 the family lacks takes harfrust's stand-in
/// in the family's face under Basic shaping, as under Advanced shaping, at
/// harfrust's width, at 400 and 700 (F-740: before, it walked to another
/// face, or drew as the missing glyph). `"10\u{00A0}kg"` in Tuffy, which
/// lacks U+00A0, draws Tuffy's space under both. The control: each static
/// family lacks some of the set, so the stand-in is what is compared.
#[test]
fn a_missing_space_character_takes_the_faces_space_under_both_shapings() {
    for (library, family) in families() {
        let mut fonts = library.font_system();
        let lacked = (STAND_INS.iter())
            .filter(|&&c| !maps(&mut fonts, family, 400, c))
            .count();
        assert!(
            family == ".SF NS" || lacked > 0,
            "{family} has every stand-in character"
        );
        for weight in [400, 700] {
            for c in STAND_INS {
                let text = String::from(c);
                let basic = shaped(&mut fonts, &text, family, weight, Shaping::Basic);
                let advanced = shaped(&mut fonts, &text, family, weight, Shaping::Advanced);
                assert_eq!(basic, advanced, "{family} {weight}: {c:?}");
            }
        }
    }
    let library = bundled_only();
    let mut fonts = library.font_system();
    assert!(!maps(&mut fonts, "Tuffy", 400, '\u{00A0}'));
    let space = shaped(&mut fonts, " ", "Tuffy", 400, Shaping::Advanced)[0];
    for shaping in [Shaping::Basic, Shaping::Advanced] {
        let glyphs = shaped(&mut fonts, "10\u{00A0}kg", "Tuffy", 400, shaping);
        assert_eq!(
            (glyphs[2].0, glyphs[2].1),
            (space.0, space.1),
            "{shaping:?}"
        );
        assert!(glyphs.iter().all(|glyph| glyph.0 == space.0), "{shaping:?}");
    }
}

/// `⌘`, which Plex lacks, walks to `.SF NS` and takes its advance at the
/// asked weight under Basic shaping, as under Advanced shaping, to the bit
/// (F-740: at 700 the walked face's advance was its default instance's).
/// The control: it draws in `.SF NS`, whose `⌘` is wider at 700 than at
/// 400.
#[cfg(target_os = "macos")]
#[test]
fn a_walked_variable_face_draws_its_advance_at_the_asked_weight() {
    let library = bundled_and_sf_ns();
    let mut fonts = library.font_system();
    let at = |fonts: &mut cosmic_text::FontSystem, weight, shaping| {
        shaped(fonts, "\u{2318}", PLEX_FAMILY, weight, shaping)
    };
    for weight in [400, 700] {
        let basic = at(&mut fonts, weight, Shaping::Basic);
        assert_eq!(basic, at(&mut fonts, weight, Shaping::Advanced), "{weight}");
    }
    let (regular, bold) = (
        at(&mut fonts, 400, Shaping::Advanced)[0],
        at(&mut fonts, 700, Shaping::Advanced)[0],
    );
    assert_eq!((regular.0, bold.0), (sf_ns(&library), sf_ns(&library)));
    assert!(bold.2 > regular.2, "{regular:?} {bold:?}");
}

/// A character the run's face lacks with no stand-in there walks, and a
/// walked face that lacks it too draws harfrust's stand-in under Basic
/// shaping, as under Advanced shaping: U+2011 asked in Noto Sans Myanmar
/// (which lacks U+2011 and U+2010) draws Apple SD Gothic Neo's U+2010
/// (which lacks U+2011 only). The control: no face of the library has
/// U+2011.
#[cfg(target_os = "macos")]
#[test]
fn a_walked_face_draws_its_stand_in() {
    const MYANMAR: &str = "Noto Sans Myanmar";
    const GOTHIC: &str = "Apple SD Gothic Neo";
    let files = |family: &str| -> Vec<std::path::PathBuf> {
        let mut files: Vec<_> = (curated().db.faces())
            .filter(|face| face.families.iter().any(|(name, _)| name == family))
            .filter_map(|face| match &face.source {
                fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => {
                    Some(path.clone())
                }
                fontdb::Source::Binary(_) => None,
            })
            .collect();
        files.sort();
        files.dedup();
        assert!(!files.is_empty(), "{family}");
        files
    };
    let mut builder = crate::library::tests::bundled();
    for path in files(MYANMAR).into_iter().chain(files(GOTHIC)) {
        builder = builder.font_data(std::fs::read(path).expect("a host face"));
    }
    let library = builder.default_family(MYANMAR).build();
    let mut fonts = library.font_system();
    let ids: Vec<_> = library.db.faces().map(|face| face.id).collect();
    for id in ids {
        let font = fonts.get_font(id, Weight(400)).expect("a face");
        assert_eq!(font.as_swash().charmap().map('\u{2011}'), 0);
    }
    let dash = shaped(&mut fonts, "\u{2010}", GOTHIC, 400, Shaping::Advanced)[0];
    for shaping in [Shaping::Basic, Shaping::Advanced] {
        let glyphs = shaped(&mut fonts, "\u{2011}", MYANMAR, 400, shaping);
        assert_eq!(glyphs, [dash], "{shaping:?}");
    }
}
