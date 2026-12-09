//! Tests: a glyph key carries the weight its face draws (F-712).
//!
//! A face with no `wght` axis draws its own weight whatever weight a style
//! asks for (a family's nearest face since F-688, or a fallback face), so
//! its glyphs key at that weight: a bold and a regular label in IBM Plex
//! Sans, bundled as Regular alone, share every key, and a glyph is rastered
//! and stored once instead of once per asked weight. A variable face keys
//! the asked weight, clamped to its axis as the rasterizer clamps it. The
//! prewarm report gives the weight the face draws beside the asked one.

use std::collections::HashSet;

use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled};
use crate::raster::DrawnWeight;
use crate::{
    FontFamily, FontLibrary, FontSpec, FontWeight, GlyphKey, GlyphRasterizer, RasterImage,
    TextEngine, TextStyle,
};

const SAMPLE: &str = "Sphinx of black quartz";
const PLEX_FAMILY: &str = "IBM Plex Sans";

const WEIGHTS: [FontWeight; 5] = [
    FontWeight::Thin,
    FontWeight::Normal,
    FontWeight::SemiBold,
    FontWeight::Bold,
    FontWeight::Black,
];

/// Tuffy (one face, 500) and IBM Plex Sans (Regular and Italic, 400): no
/// host font, no variable face.
fn bundled_only() -> FontLibrary {
    bundled()
        .font_data(TUFFY)
        .font_data(PLEX)
        .font_data(PLEX_ITALIC)
        .default_family("Tuffy")
        .build()
}

/// Each glyph's key and position for `text` in `style`.
fn located(engine: &mut TextEngine, text: &str, style: &TextStyle) -> Vec<(GlyphKey, [i32; 2])> {
    let shaped = engine.shape_style(text, style, None, 1.0);
    (shaped.glyph_runs().iter())
        .flat_map(|run| run.located())
        .collect()
}

/// `key` at weight `weight`, as a glyph was keyed before F-712 when its
/// style asked for `weight`.
fn at_weight(library: &FontLibrary, key: GlyphKey, weight: u16) -> GlyphKey {
    let (table, tag) = library.face_table();
    let id = table.id_of(key.face_index()).expect("a library face");
    let mut cache = key.cache_key(id);
    cache.font_weight = fontdb::Weight(weight);
    GlyphKey::of(tag, key.face_index(), &cache)
}

/// The pixels and their placement `key` rasters to.
fn raster(
    faces: &mut crate::RasterFaces,
    rasterizer: &mut GlyphRasterizer,
    key: GlyphKey,
) -> (bool, [u32; 2], [i32; 2], Vec<u8>) {
    let mut image = RasterImage::new();
    let drawn = faces
        .rasterize(key, rasterizer, &mut image)
        .expect("a library face");
    (drawn, image.size(), image.offset(), image.pixels().to_vec())
}

/// Plex asked at every weight from 100 to 900 draws Plex Regular with the
/// same keys at the same places, each keyed at 400: one key per glyph in
/// all, where each asked weight used to make a key of its own. Each glyph
/// rasters to the pixels its key at the asked weight rasters to, so the
/// keys a weight no longer makes drew nothing else.
#[test]
fn a_static_face_keys_each_glyph_once_whatever_weight_is_asked() {
    let library = bundled_only();
    let mut engine = TextEngine::new(&library);
    let plex = TextStyle::default().font_family(PLEX_FAMILY);
    let regular = located(&mut engine, SAMPLE, &plex);
    let glyphs: HashSet<GlyphKey> = regular.iter().map(|(key, _)| *key).collect();
    assert!(regular.iter().all(|(key, _)| key.weight() == 400));
    let mut keys = HashSet::new();
    let mut faces = library.raster_faces();
    let mut rasterizer = GlyphRasterizer::new();
    for weight in WEIGHTS {
        let drawn = located(&mut engine, SAMPLE, &plex.weight(weight));
        assert_eq!(drawn, regular, "{weight:?}");
        keys.extend(drawn.iter().map(|(key, _)| *key));
        for key in &glyphs {
            let asked = at_weight(&library, *key, weight.to_numeric());
            assert_eq!(
                raster(&mut faces, &mut rasterizer, *key),
                raster(&mut faces, &mut rasterizer, asked),
                "{weight:?}: {key:?}"
            );
        }
    }
    assert_eq!(
        keys.len(),
        glyphs.len(),
        "one key a glyph, not one a weight"
    );
    // Tuffy's one face is 500: every asked weight keys at 500.
    for weight in WEIGHTS {
        let tuffy = TextStyle::default().weight(weight);
        let drawn = located(&mut engine, SAMPLE, &tuffy);
        assert!(
            drawn.iter().all(|(key, _)| key.weight() == 500),
            "{weight:?}"
        );
    }
}

/// A shape whose first line is empty takes its asked weight from the first
/// glyph it has: a bold Plex label after a line break keys at Plex
/// Regular's 400, as it does on one line.
#[test]
fn a_shape_whose_first_line_is_empty_keys_the_drawn_weight() {
    let library = bundled_only();
    let mut engine = TextEngine::new(&library);
    let bold = TextStyle::default().font_family(PLEX_FAMILY).bold();
    let shaped = engine.shape_style("\nA", &bold, None, 1.0);
    let runs = shaped.glyph_runs();
    assert!(
        runs.len() == 2 && runs[0].glyphs.is_empty() && runs[1].glyphs.len() == 1,
        "an empty first line, then one glyph"
    );
    let keys: Vec<GlyphKey> = (runs.iter())
        .flat_map(|run| run.located())
        .map(|(key, _)| key)
        .collect();
    let one_line: Vec<GlyphKey> = (located(&mut engine, "A", &bold).into_iter())
        .map(|(key, _)| key)
        .collect();
    assert_eq!(keys, one_line);
    assert_eq!(keys[0].weight(), 400);
}

/// A colour face draws its own weight too: `👍` in a regular and a bold
/// Plex label falls back to Apple Color Emoji, a static bitmap face, with
/// one key, which rasters the pixels its key at either asked weight
/// rasters to.
#[cfg(target_os = "macos")]
#[test]
fn a_static_colour_fallback_face_keys_each_glyph_once() {
    let library = FontLibrary::builder()
        .font_data(TUFFY)
        .font_data(PLEX)
        .font_data(PLEX_ITALIC)
        .build();
    let mut engine = TextEngine::new(&library);
    let plex = TextStyle::default().font_family(PLEX_FAMILY);
    let regular = located(&mut engine, "\u{1F44D}", &plex);
    assert_eq!(located(&mut engine, "\u{1F44D}", &plex.bold()), regular);
    let [(key, _)] = regular[..] else {
        panic!("one glyph: {regular:?}")
    };
    let (table, _) = library.face_table();
    let face = (table.id_of(key.face_index()))
        .and_then(|id| library.db.face(id))
        .expect("a library face");
    assert!(
        face.families
            .iter()
            .any(|(name, _)| name == "Apple Color Emoji"),
        "{:?}",
        face.families
    );
    assert_eq!(key.weight(), face.weight.0);
    let mut faces = library.raster_faces();
    let mut rasterizer = GlyphRasterizer::new();
    let drawn = raster(&mut faces, &mut rasterizer, key);
    assert!(drawn.0 && !drawn.3.is_empty(), "a colour image");
    for weight in [400, 700] {
        let asked = at_weight(&library, key, weight);
        assert_eq!(
            raster(&mut faces, &mut rasterizer, asked),
            drawn,
            "{weight}"
        );
    }
}

/// One shape that changes face keys each glyph at its own face's drawn
/// weight, the face's rule worked out again at each change, either way: in
/// a bold `.SF NS` label `A` keys 700 (a variable face, within its axis)
/// and `👍` falls back to Apple Color Emoji, a static face, keyed at its
/// own weight.
#[cfg(target_os = "macos")]
#[test]
fn a_shape_that_changes_face_keys_each_glyph_at_its_face_s_weight() {
    let library = FontLibrary::builder().default_family(".SF NS").build();
    let mut engine = TextEngine::new(&library);
    let bold = TextStyle::default().bold();
    let drawn = located(&mut engine, "A\u{1F44D}A\u{1F44D}", &bold);
    let (table, _) = library.face_table();
    let glyphs: Vec<(bool, u16, u16)> = (drawn.iter())
        .map(|(key, _)| {
            let face = (table.id_of(key.face_index()))
                .and_then(|id| library.db.face(id))
                .expect("a library face");
            let emoji = (face.families.iter()).any(|(name, _)| name == "Apple Color Emoji");
            (emoji, key.weight(), face.weight.0)
        })
        .collect();
    assert_eq!(glyphs.len(), 4, "{glyphs:?}");
    for (at, (emoji, key, own)) in glyphs.iter().enumerate() {
        if at % 2 == 0 {
            assert!(!emoji, "{glyphs:?}");
            assert_eq!(*key, 700, "{glyphs:?}");
        } else {
            assert!(emoji, "{glyphs:?}");
            assert_eq!(key, own, "{glyphs:?}");
            assert_ne!(*key, 700, "{glyphs:?}");
        }
    }
}

/// Every glyph keys the weight its own face draws at the asked weight
/// ([`DrawnWeight::at`]), read here from the face its key names, whichever
/// faces a shape changes between and in whichever order: a static family
/// (Plex, Tuffy) and a variable one (`.SF NS`), each alone and with a
/// colour fallback face (Apple Color Emoji) before, after and between its
/// glyphs, at five weights. Holds for any way `note_faces` orders its work,
/// so the same shapes key alike under each.
#[cfg(target_os = "macos")]
#[test]
fn every_glyph_keys_the_weight_its_own_face_draws() {
    let library = FontLibrary::builder()
        .font_data(TUFFY)
        .font_data(PLEX)
        .font_data(PLEX_ITALIC)
        .default_family(".SF NS")
        .build();
    let mut engine = TextEngine::new(&library);
    let (table, _) = library.face_table();
    let texts = [
        SAMPLE,
        "A\u{1F44D}A",
        "\u{1F44D}A",
        "A\u{1F44D}",
        "\u{1F44D}A\u{1F44D}",
    ];
    let (mut rewritten, mut kept) = (0, 0);
    for family in [None, Some(PLEX_FAMILY), Some("Tuffy")] {
        for weight in WEIGHTS {
            let style = family
                .map_or_else(TextStyle::default, |family| {
                    TextStyle::default().font_family(family)
                })
                .weight(weight);
            let asked = fontdb::Weight(weight.to_numeric());
            for text in texts {
                for (key, _) in located(&mut engine, text, &style) {
                    let id = table.id_of(key.face_index()).expect("a library face");
                    let font = engine.font_of(key).expect("a face the engine opened");
                    let drawn = DrawnWeight::of(font.as_swash(), id, &library.db).at(asked);
                    assert_eq!(key.weight(), drawn.0, "{family:?} {weight:?} {text:?}");
                    if drawn == asked {
                        kept += 1;
                    } else {
                        rewritten += 1;
                    }
                }
            }
        }
    }
    assert!(
        rewritten > 0 && kept > 0,
        "{rewritten} glyphs keyed at another weight, {kept} at the asked one"
    );
}

/// The system UI face, `.SF NS`, has a `wght` axis: each asked weight keys
/// its own instance, as before.
#[cfg(target_os = "macos")]
#[test]
fn a_variable_face_keys_the_asked_weight() {
    let sf_ns = std::fs::read("/System/Library/Fonts/SFNS.ttf").expect("the system UI face");
    let library = bundled().font_data(sf_ns).default_family(".SF NS").build();
    let mut engine = TextEngine::new(&library);
    for weight in WEIGHTS {
        let drawn = located(&mut engine, SAMPLE, &TextStyle::default().weight(weight));
        let at = weight.to_numeric();
        assert!(
            drawn.iter().all(|(key, _)| key.weight() == at),
            "{weight:?}"
        );
    }
}

/// The family name of the one face in `data`, from a font database of its
/// own.
#[cfg(target_os = "macos")]
fn family_of(data: &[u8]) -> String {
    let mut db = fontdb::Database::new();
    db.load_font_data(data.to_vec());
    let face = db.faces().next().expect("a face");
    face.families[0].0.clone()
}

/// A variable face asked past its `wght` axis keys the axis's end, rounded
/// outward, at every such weight, and inside the axis the asked weight.
/// New York's axis is 400 to 1000, so Thin, ExtraLight and Light key 400;
/// SF Mono's is 294.67 to 900, a fractional end, so Thin and ExtraLight
/// key 294. Each clamped glyph rasters the pixels its key at the asked
/// weight rasters to (the face draws its axis's end for both), and each
/// weight inside the axis keys apart.
#[cfg(target_os = "macos")]
#[test]
fn a_variable_face_asked_past_its_axis_keys_the_axis_end() {
    let cases: [(&str, &[FontWeight], u16, &[FontWeight]); 2] = [
        (
            "/System/Library/Fonts/NewYork.ttf",
            &[FontWeight::Thin, FontWeight::ExtraLight, FontWeight::Light],
            400,
            &[FontWeight::Medium, FontWeight::Bold, FontWeight::Black],
        ),
        (
            "/System/Library/Fonts/SFNSMono.ttf",
            &[FontWeight::Thin, FontWeight::ExtraLight],
            294,
            &[FontWeight::Light, FontWeight::Normal, FontWeight::Bold],
        ),
    ];
    for (path, past, end, inside) in cases {
        let data = std::fs::read(path).expect("a system face");
        let family = family_of(&data);
        let library = bundled().font_data(data).build();
        let (table, _) = library.face_table();
        let mut engine = TextEngine::new(&library);
        let mut faces = library.raster_faces();
        let mut rasterizer = GlyphRasterizer::new();
        let style = TextStyle::default().font_family(family.as_str());
        let clamped = located(&mut engine, SAMPLE, &style.weight(past[0]));
        for (key, _) in &clamped {
            let face = (table.id_of(key.face_index()))
                .and_then(|id| library.db.face(id))
                .expect("a library face");
            assert!(
                face.families.iter().any(|(name, _)| *name == family),
                "{path}: drawn in {:?}",
                face.families
            );
            assert_eq!(key.weight(), end, "{path}");
        }
        for weight in past {
            let drawn = located(&mut engine, SAMPLE, &style.weight(*weight));
            assert_eq!(drawn, clamped, "{path} {weight:?}");
            for (key, _) in &drawn {
                let asked = at_weight(&library, *key, weight.to_numeric());
                assert_eq!(
                    raster(&mut faces, &mut rasterizer, *key),
                    raster(&mut faces, &mut rasterizer, asked),
                    "{path} {weight:?}: {key:?}"
                );
            }
        }
        let mut keys: HashSet<GlyphKey> = clamped.iter().map(|(key, _)| *key).collect();
        for weight in inside {
            let drawn = located(&mut engine, SAMPLE, &style.weight(*weight));
            for (key, _) in &drawn {
                assert_eq!(key.weight(), weight.to_numeric(), "{path} {weight:?}");
                assert!(
                    !keys.contains(key),
                    "{path} {weight:?}: {key:?} keyed apart"
                );
            }
            keys.extend(drawn.iter().map(|(key, _)| *key));
        }
    }
}

/// The rule itself: a static face draws its own weight; a variable face
/// the asked one within its axis, past it the axis's end rounded outward,
/// which the rasterizer's clamp takes back onto the end.
#[test]
fn the_drawn_weight_is_the_face_s_own_or_the_asked_one_on_the_axis() {
    let own = DrawnWeight::Own(fontdb::Weight(500));
    for asked in [100, 400, 500, 900] {
        assert_eq!(own.at(fontdb::Weight(asked)), fontdb::Weight(500));
    }
    let axis = DrawnWeight::Axis {
        min: 250.5,
        max: 650.5,
    };
    let cases = [
        (100, 250),
        (250, 250),
        (251, 251),
        (400, 400),
        (650, 650),
        (651, 651),
        (900, 651),
    ];
    for (asked, drawn) in cases {
        assert_eq!(
            axis.at(fontdb::Weight(asked)),
            fontdb::Weight(drawn),
            "{asked}"
        );
        assert_eq!(
            f32::from(drawn).clamp(250.5, 650.5),
            f32::from(asked).clamp(250.5, 650.5),
            "{asked}: the rasterizer's coordinate"
        );
    }
}

/// The prewarm report gives the weight each style's face draws beside the
/// weight it asked for: bold Plex draws 400, Tuffy at any weight 500. Its
/// face key is the one its glyphs carry, so bold and regular Plex prewarm
/// one face.
#[test]
fn the_prewarm_report_gives_the_drawn_weight_beside_the_asked_one() {
    let library = bundled_only();
    let plex = Some(FontFamily::intern(PLEX_FAMILY));
    let specs = [
        FontSpec::new(plex, FontWeight::Bold),
        FontSpec::new(plex, FontWeight::Normal),
        FontSpec::new(None, FontWeight::Normal),
        FontSpec::new(None, FontWeight::Black),
    ];
    let mut engine = TextEngine::new(&library);
    let report = engine.prewarm(&specs);
    let weights: Vec<_> = (report.styles.iter())
        .map(|style| (style.spec.weight.to_numeric(), style.drawn_weight()))
        .collect();
    assert_eq!(
        weights,
        [
            (700, Some(400)),
            (400, Some(400)),
            (400, Some(500)),
            (900, Some(500))
        ]
    );
    assert_eq!(report.styles[0].face, report.styles[1].face);
    for (spec, style) in specs.iter().zip(&report.styles) {
        let face = style.face.expect("a face");
        for (key, _) in located(&mut engine, SAMPLE, &spec.text_style()) {
            assert_eq!(key.weight(), face.weight.0, "{spec:?}");
        }
    }
}
