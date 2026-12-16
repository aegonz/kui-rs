//! The icon tables over the real set and over the test face, whose glyphs
//! are known: which glyph each code names, the box each icon's ink stays
//! inside, what the build refuses, and that text never sees the faces.

use std::panic::{AssertUnwindSafe, catch_unwind};

use cosmic_text::CacheKeyFlags;
use kui_icons::{PHOSPHOR, PLUS, USER_GEAR};
use kui_types::catalog::CatalogId;
use kui_types::icon::{IconId, IconSet, IconWeight, IconWeights};

use super::{IconGlyph, WEIGHTS, icon_em_px};
use crate::library::tests::{PLEX, TUFFY, bundled};
use crate::numeric::tests::otf::{self, IconFace};
use crate::raster::tests::keys_of;
use crate::{
    DeclaredStyles, FamilyStatus, FontLibrary, GlyphKey, GlyphRasterizer, RasterFaces, RasterImage,
    TextEngine, TextStyle,
};

/// The icon steps a theme names, in points.
const STEPS: [f32; 5] = [12.0, 16.0, 20.0, 24.0, 32.0];
/// Display scales, a fractional one too.
const SCALES: [f32; 3] = [1.0, 1.5, 2.0];

/// The test face's private-use codes.
const CODES: &[u32] = &[0xE000, 0xE001, 0xE002, 0xE003];

/// The committed test face.
const TEST_FACE: &[u8] = include_bytes!("../../fonts/KuiTestIcons.ttf");

/// A set of the test id whose faces are `faces`.
fn set_of(faces: [Option<&IconFace>; 3]) -> &'static IconSet {
    named("test", CatalogId::TEST, faces)
}

fn named(name: &'static str, id: CatalogId, faces: [Option<&IconFace>; 3]) -> &'static IconSet {
    Box::leak(Box::new(IconSet {
        id,
        name,
        faces: faces.map(|face| face.map(|face| &*face.build().leak())),
        codes: CODES,
        licence: "none",
    }))
}

/// Icon `index` of the test set.
const fn test_icon(index: u16) -> IconId {
    IconId {
        set: CatalogId::TEST,
        index,
    }
}

fn library_with(sets: &[&'static IconSet]) -> FontLibrary {
    bundled()
        .font_data(TUFFY)
        .default_family("Tuffy")
        .icon_sets(sets)
        .build()
}

/// What the build of a library with `sets` panics with.
fn refusal(sets: &[&'static IconSet]) -> String {
    let built = catch_unwind(AssertUnwindSafe(|| library_with(sets)));
    let payload = built.expect_err("the build is refused");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|&text| text.to_owned()))
        .expect("a message")
}

/// The box `key` rasters into with its origin at `pen`, or `None` for no
/// pixels: what the raster thread draws, read off its image.
fn raster_box(
    faces: &mut RasterFaces,
    rasterizer: &mut GlyphRasterizer,
    image: &mut RasterImage,
    IconGlyph { key, pen, .. }: IconGlyph,
) -> Option<[i32; 4]> {
    let drawn = faces
        .rasterize(key, rasterizer, image)
        .expect("the key's face opens");
    assert!(!image.is_color(), "{key:?}");
    let ([left, top], [width, height]) = (image.offset(), image.size().map(|side| side as i32));
    (drawn && width > 0 && height > 0).then(|| {
        let (left, top) = (pen[0] + left, pen[1] + top);
        [left, top, left + width, top + height]
    })
}

/// How far `outer` reaches past `inner` on each side.
fn slack(outer: [i32; 4], inner: [i32; 4]) -> [i32; 4] {
    [
        inner[0] - outer[0],
        inner[1] - outer[1],
        outer[2] - inner[2],
        outer[3] - inner[3],
    ]
}

/// Every icon of the shipped set has a glyph of its own in every weight,
/// the one its face maps the icon's code to.
#[test]
fn icon_codes_map_in_every_weight() {
    let library = library_with(&[&PHOSPHOR]);
    assert_eq!(PHOSPHOR.codes.len(), 256, "anchor: the whole set");
    for weight in WEIGHTS {
        let face = swash::FontRef::from_index(PHOSPHOR.face(weight).expect("a face"), 0)
            .expect("the face reads");
        let mut glyphs: Vec<u16> = (PHOSPHOR.codes.iter().enumerate())
            .map(|(index, &code)| {
                let id = IconId {
                    set: PHOSPHOR.id,
                    index: index as u16,
                };
                let icon = library.icon(id, weight, 16).expect("in the set");
                assert_ne!(icon.key.glyph_id(), 0, "{weight:?} {index}");
                assert_eq!(icon.key.glyph_id(), face.charmap().map(code), "{weight:?}");
                icon.key.glyph_id()
            })
            .collect();
        glyphs.sort_unstable();
        glyphs.dedup();
        assert_eq!(
            glyphs.len(),
            PHOSPHOR.codes.len(),
            "{weight:?}: a glyph each"
        );
    }
    // A weight missing one of the codes is refused, with the weight and
    // the icon named.
    let whole = IconFace::default();
    let short = IconFace {
        glyphs: vec![1, 2, 3],
        ..IconFace::default()
    };
    let said = refusal(&[set_of([Some(&whole), None, Some(&short)])]);
    assert_eq!(said, "icon set \"test\", Fill: no glyph for icon 3, U+E003");
}

/// A weight reads its own face and its own record: two faces that map the
/// same codes to different glyphs, and the shipped set, whose three faces
/// give an icon the same glyph id, so only the face and the box tell them
/// apart.
#[test]
fn icon_weight_reads_its_own_face() {
    let reversed = IconFace {
        glyphs: vec![4, 3, 2, 1],
        ..IconFace::default()
    };
    let set = set_of([Some(&IconFace::default()), None, Some(&reversed)]);
    let library = library_with(&[set, &PHOSPHOR]);
    let icon = |id, weight| library.icon(id, weight, 1_024).expect("held");
    for index in 0..4 {
        let (regular, fill) = (
            icon(test_icon(index), IconWeight::Regular),
            icon(test_icon(index), IconWeight::Fill),
        );
        assert_eq!(regular.key.glyph_id(), index + 1);
        assert_eq!(fill.key.glyph_id(), 4 - index);
        let mirror = icon(test_icon(3 - index), IconWeight::Regular);
        assert_eq!(fill.ink, mirror.ink, "{index}: the box of its own glyph");
    }
    let mut faces = library.raster_faces();
    let icons = WEIGHTS.map(|weight| {
        let icon = icon(PLUS, weight);
        let opened = faces.font(icon.key).expect("the face opens");
        let data = PHOSPHOR.face(weight).expect("a face");
        assert_eq!(opened.as_swash().data.len(), data.len(), "{weight:?}");
        icon
    });
    let [regular, bold, fill] = icons;
    assert_eq!(regular.key.glyph_id(), bold.key.glyph_id(), "anchor");
    assert_ne!(regular.key.face_index(), bold.key.face_index());
    assert_ne!(bold.key.face_index(), fill.key.face_index());
    assert_ne!(regular.ink, bold.ink);
}

/// What the library lacks has no glyph: a set it was not given, an index
/// past the set, a weight the set has no face of. Nor has a size of nothing
/// or one past the largest.
#[test]
fn what_the_library_lacks_is_none() {
    let library = library_with(&[set_of([Some(&IconFace::default()), None, None])]);
    let icon = |id, weight, px| library.icon(id, weight, px);
    assert!(icon(test_icon(0), IconWeight::Regular, 16).is_some());
    assert_eq!(icon(USER_GEAR, IconWeight::Regular, 16), None, "the set");
    assert_eq!(icon(test_icon(4), IconWeight::Regular, 16), None, "index");
    assert_eq!(icon(test_icon(0), IconWeight::Bold, 16), None, "the weight");
    assert_eq!(icon(test_icon(0), IconWeight::Regular, 0), None, "no size");
    assert!(icon(test_icon(0), IconWeight::Regular, 1_024).is_some());
    assert_eq!(icon(test_icon(0), IconWeight::Regular, 1_025), None, "huge");
}

/// A face with a colour table is refused: an icon is drawn in one ink.
#[test]
fn icon_face_with_colour_table_refused() {
    for tag in [b"COLR", b"sbix", b"CBDT", b"CBLC", b"SVG "] {
        let coloured = IconFace {
            extra: vec![(*tag, vec![0; 16])],
            ..IconFace::default()
        };
        let said = refusal(&[set_of([Some(&coloured), None, None])]);
        assert!(
            said.starts_with("icon set \"test\", Regular: the face has a colour table (")
                && said.contains(std::str::from_utf8(tag).expect("ASCII")),
            "{said}"
        );
    }
}

/// Text never reaches an icon face, by fallback or by its family's name,
/// while a raster thread opens it. The control is the same face as a font
/// of the app's, which the same text does reach.
#[test]
fn icon_face_not_in_text_fallback() {
    let face = IconFace::default();
    let set = set_of([Some(&face), None, None]);
    let icons = library_with(&[set]);
    let text = bundled()
        .font_data(TUFFY)
        .font_data(face.build().leak())
        .default_family("Tuffy")
        .build();
    // A private-use code and a character (a snowman), both the face's and
    // neither Tuffy's.
    let drawn_from = |library: &FontLibrary, family: Option<&str>| {
        let mut engine = TextEngine::new(library);
        let mut style = TextStyle::default().font_size(16.0);
        if let Some(family) = family {
            style = style.font_family(family);
        }
        keys_of(&mut engine, "\u{E000}\u{2603}", &style, 1.0)
            .iter()
            .map(|key| (key.face_index(), key.glyph_id()))
            .collect::<Vec<_>>()
    };
    assert_eq!(drawn_from(&text, None), [(1, 1), (1, 1)], "the control");
    for family in [None, Some(face.family)] {
        let drawn = drawn_from(&icons, family);
        assert!(
            !drawn.is_empty() && drawn.iter().all(|&(face, _)| face == 0),
            "{family:?}: Tuffy's .notdef, not an icon: {drawn:?}"
        );
    }
    assert_eq!(text.status(face.family.into()), FamilyStatus::Installed);
    assert_eq!(icons.status(face.family.into()), FamilyStatus::Missing);
    assert_eq!(icons.status("Tuffy".into()), FamilyStatus::Installed);
    assert_eq!(icons.face_count(), 2, "the icon face is held");
    let icon = icons.icon(test_icon(0), IconWeight::Regular, 16);
    assert!(icons.raster_faces().font(icon.expect("held").key).is_ok());
}

/// Every text face has the same index with icon sets as without, over
/// curated host fonts too: the icon faces take the database slots curation
/// freed, among text's, and still come last.
#[cfg(target_os = "macos")]
#[test]
fn icon_faces_come_after_every_text_face() {
    let names = |sets: &[&'static IconSet]| -> Vec<String> {
        let library = FontLibrary::builder()
            .font_data(TUFFY)
            .font_data(PLEX)
            .icon_sets(sets)
            .build();
        let build = library.build_info();
        assert!(build.system_faces > build.faces, "anchor: slots are freed");
        let (table, _) = library.face_table();
        (0..library.face_count() as u16)
            .map(|index| {
                let face = library.db.face(table.id_of(index).expect("in the table"));
                face.expect("in the database").post_script_name.clone()
            })
            .collect()
    };
    let (without, with) = (names(&[]), names(&[&PHOSPHOR]));
    assert_eq!(with.len(), without.len() + 3);
    assert_eq!(with[..without.len()], without);
}

/// The text a library draws is the same glyphs of the same faces with icon
/// sets as without.
#[test]
fn icon_sets_change_no_text() {
    let library = |sets: &[&'static IconSet]| {
        bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .default_family("Tuffy")
            .icon_sets(sets)
            .build()
    };
    let words = |library: &FontLibrary| {
        let mut engine = TextEngine::new(library);
        let mut words = Vec::new();
        for style in [
            TextStyle::default(),
            TextStyle::default().font_family("IBM Plex Sans").bold(),
        ] {
            // The last character is in Plex alone: a fallback.
            for key in keys_of(&mut engine, "Wave 12.5 \u{20B9}", &style, 2.0) {
                // All but the library's tag.
                words.push(key.to_bits()[1..].to_vec());
            }
        }
        words
    };
    let without = words(&library(&[]));
    assert!(without.len() > 20, "anchor: glyphs to compare");
    assert_eq!(words(&library(&[&PHOSPHOR])), without);
}

/// Every icon, in every weight, at every step and scale: the table's box
/// covers what the raster thread draws, and no side of it is more than a
/// pixel past it (so it is the ink's box, not the glyph header's, which in
/// this set is the em's on the left, top and bottom).
#[test]
fn icon_box_covers_ink() {
    let library = library_with(&[&PHOSPHOR]);
    let mut faces = library.raster_faces();
    let mut rasterizer = GlyphRasterizer::new();
    let mut image = RasterImage::new();
    let mut sizes: Vec<u16> = (STEPS.iter())
        .flat_map(|step| SCALES.map(|scale| icon_em_px(*step, scale)))
        .collect();
    sizes.sort_unstable();
    sizes.dedup();
    assert_eq!(sizes, [12, 16, 18, 20, 24, 30, 32, 36, 40, 48, 64]);
    let mut past_the_em = 0;
    for weight in WEIGHTS {
        for index in 0..PHOSPHOR.codes.len() as u16 {
            let id = IconId {
                set: PHOSPHOR.id,
                index,
            };
            for &em in &sizes {
                let icon = library.icon(id, weight, em).expect("in the set");
                let at = format!("{weight:?} {index} at {em}");
                let drawn = raster_box(&mut faces, &mut rasterizer, &mut image, icon)
                    .unwrap_or_else(|| panic!("{at}: no ink"));
                let slack = slack(icon.ink, drawn);
                assert!(
                    slack.iter().all(|side| (0..=1).contains(side)),
                    "{at}: the box {:?}, the raster {drawn:?}",
                    icon.ink
                );
                past_the_em += u32::from(icon.ink[2] > i32::from(em));
            }
        }
    }
    assert!(past_the_em > 0, "anchor: some ink reaches past the em");
}

/// The test face's boxes, worked by hand: a glyph inside the em, one
/// whose corners fall between pixels, one past the em on every side, and
/// one with no ink. Its glyph headers all say the em.
#[test]
fn icon_boxes_are_the_outlines() {
    let library = library_with(&[set_of([Some(&IconFace::default()), None, None])]);
    let icon = |index, em| {
        let icon = library
            .icon(test_icon(index), IconWeight::Regular, em)
            .expect("in the set");
        (icon.pen, icon.ink)
    };
    // At 16 px a pixel is 64 units: the baseline is 15 down.
    assert_eq!(icon(0, 16), ([0, 15], [2, 2, 14, 14]));
    assert_eq!(icon(1, 16), ([0, 15], [1, 0, 15, 15]));
    assert_eq!(icon(2, 16), ([0, 15], [-1, -1, 17, 17]));
    assert_eq!(icon(3, 16), ([0, 15], [0, 15, 0, 15]), "empty");
    // At 24 px the baseline is 22.5 down: the origin's row is 23, and the
    // key raises the glyph half a pixel, so the centred square stays so.
    assert_eq!(icon(0, 24), ([0, 23], [3, 3, 21, 21]));
    // At the em, a pixel a unit.
    assert_eq!(icon(1, 1_024), ([0, 960], [101, 59, 919, 957]));
    let mut faces = library.raster_faces();
    let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
    for index in 0..4 {
        let icon = library
            .icon(test_icon(index), IconWeight::Regular, 24)
            .expect("in the set");
        match raster_box(&mut faces, &mut rasterizer, &mut image, icon) {
            Some(drawn) => assert!(
                slack(icon.ink, drawn)
                    .iter()
                    .all(|side| (0..=1).contains(side)),
                "{index}: {icon:?}, {drawn:?}"
            ),
            None => assert_eq!(index, 3),
        }
    }
}

/// A centred icon stays centred where its baseline falls between pixels
/// (22.5 down at 24 px, 37.5 at 40): the plus draws the same upside down as
/// upright, mirrored, and turned a quarter, so its horizontal bar's edges
/// read as its vertical bar's do. With the baseline on a whole pixel it
/// would sit half a pixel low, half the coverage off.
#[test]
fn icon_stays_centred_between_pixels() {
    let library = library_with(&[&PHOSPHOR]);
    let mut faces = library.raster_faces();
    let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
    for (em, bin) in [(24_u16, 2), (40, 2), (32, 0)] {
        let icon = library.icon(PLUS, IconWeight::Regular, em).expect("held");
        let [left, top, right, _] =
            raster_box(&mut faces, &mut rasterizer, &mut image, icon).expect("the plus has ink");
        // Its coverage over the em square.
        let side = i32::from(em);
        let at = |x: i32, y: i32| {
            let (column, row) = (x - left, y - top);
            let inside = column >= 0 && x < right && row >= 0;
            let pixel = inside.then(|| (row * (right - left) + column) as usize);
            (pixel.and_then(|pixel| image.pixels().get(pixel))).map_or(0, |&c| i32::from(c))
        };
        let mut inked = 0;
        for y in 0..side {
            for x in 0..side {
                let here = at(x, y);
                inked += u32::from(here > 0);
                for (turned, there) in [
                    ("upside down", at(x, side - 1 - y)),
                    ("mirrored", at(side - 1 - x, y)),
                    ("turned", at(y, x)),
                ] {
                    assert!(
                        (here - there).abs() <= 4,
                        "{em} px, {turned}: {here} at {x}, {y}, not {there}"
                    );
                }
            }
        }
        assert!(inked > 2 * u32::from(em), "anchor: a plus is drawn");
        // Last, so a key without the bin fails by the pixels above.
        assert_eq!(icon.key.y_bin(), bin, "{em}");
    }
}

/// Off a power of two the scale is not exact: at 1,000 units per em, every
/// em from 1 to 64 still gives a box that covers the raster, no side more
/// than a pixel loose.
#[test]
fn icon_boxes_hold_at_1_000_units_per_em() {
    let face = IconFace {
        upem: 1_000,
        ascent: 900,
        descent: -100,
        ..IconFace::default()
    };
    let library = library_with(&[set_of([Some(&face), None, None])]);
    let mut faces = library.raster_faces();
    let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
    for em in 1..=64 {
        for index in 0..3 {
            let icon = library
                .icon(test_icon(index), IconWeight::Regular, em)
                .expect("held");
            let drawn = raster_box(&mut faces, &mut rasterizer, &mut image, icon)
                .unwrap_or_else(|| panic!("{index} at {em}: no ink"));
            assert!(
                (slack(icon.ink, drawn).iter()).all(|side| (0..=1).contains(side)),
                "{index} at {em}: the box {:?}, the raster {drawn:?}",
                icon.ink
            );
        }
    }
}

/// Every key the table gives is coverage on a whole x pixel, unhinted, with
/// the em as its size, its y bin the baseline's quarters.
#[test]
fn icon_keys_are_unhinted() {
    let library = library_with(&[&PHOSPHOR]);
    for weight in WEIGHTS {
        let key = library.icon(USER_GEAR, weight, 24).expect("held").key;
        assert_eq!(key.flags(), CacheKeyFlags::DISABLE_HINTING, "{weight:?}");
        assert_eq!((key.x_bin(), key.y_bin(), key.variant()), (0, 2, 0));
        assert_eq!((key.font_size(), key.weight()), (24.0, 400));
        assert_eq!(key.library_tag(), library.library_tag());
    }
}

/// A set is its address: given twice it is one set, and a second set of
/// the same id is refused.
#[test]
fn icon_sets_dedupe_by_address() {
    let face = IconFace::default();
    let set = set_of([Some(&face), None, None]);
    let library = bundled()
        .font_data(TUFFY)
        .default_family("Tuffy")
        .icon_sets(&[set, &PHOSPHOR, set])
        .icon_sets(&[set])
        .build();
    assert_eq!(library.icon_sets().len(), 2);
    assert!(std::ptr::eq(
        library.icon_sets().next().expect("a set"),
        set
    ));
    assert_eq!(library.face_count(), 1 + 1 + 3, "each face once");
    let other = named("other", CatalogId::TEST, [Some(&face), None, None]);
    assert_eq!(
        refusal(&[set, other]),
        "icon sets \"test\" and \"other\" share the id CatalogId(255)"
    );
}

/// Faces an icon would be centred or sized wrongly by are refused: an
/// ascent less descent that is not the em, siblings that differ in either,
/// and data that is not one font of outlines.
#[test]
fn faces_that_cannot_place_an_icon_are_refused() {
    let face = IconFace::default();
    let refused = |other: IconFace| refusal(&[set_of([Some(&face), Some(&other), None])]);
    let tall = IconFace {
        ascent: 1_000,
        ..IconFace::default()
    };
    assert_eq!(
        refused(tall),
        "icon set \"test\", Bold: hhea's ascent of 1000 and descent of -64 do not make the em \
         of 1024"
    );
    let raised = IconFace {
        ascent: 900,
        descent: -124,
        ..IconFace::default()
    };
    assert_eq!(
        refused(raised),
        "icon set \"test\", Bold: 1024 units per em and an ascent of 900, not 1024 and 960 as \
         in the set's other faces"
    );
    let finer = IconFace {
        upem: 2_048,
        ascent: 1_920,
        descent: -128,
        ..IconFace::default()
    };
    assert!(refused(finer).starts_with("icon set \"test\", Bold: 2048 units per em"));

    let with_face = |data: Option<&'static [u8]>| -> &'static IconSet {
        Box::leak(Box::new(IconSet {
            id: CatalogId::TEST,
            name: "test",
            faces: [data, None, None],
            codes: CODES,
            licence: "none",
        }))
    };
    assert_eq!(refusal(&[with_face(None)]), "icon set \"test\" has no face");
    assert_eq!(
        refusal(&[with_face(Some(b"not a font"))]),
        "icon set \"test\", Regular: 0 fonts with a family name and a PostScript name in the \
         face's data, not one"
    );
    // Numerals with no outline table.
    assert_eq!(
        refusal(&[with_face(Some(otf::Face::A.data().leak()))]),
        "icon set \"test\", Regular: the face has no outlines"
    );
    let coarse = IconFace {
        upem: 8,
        ascent: 8,
        descent: 0,
        ..IconFace::default()
    };
    assert!(refused(coarse).ends_with("Bold: 8 units per em, under 16"));
    // A code mapped past the face's last glyph draws nothing, where an
    // icon with no contour (the last, in every test above) is let be.
    let hollow = IconFace {
        glyphs: vec![1, 2, 3, 99],
        ..IconFace::default()
    };
    assert_eq!(
        refused(hollow),
        "icon set \"test\", Bold: the outline of icon 3, U+E003, does not read"
    );
}

/// The size rule: the em rounded to a whole device pixel, at least one and
/// at most 1,024, and none for what is not a size.
#[test]
fn the_em_is_a_whole_pixel() {
    assert_eq!(icon_em_px(16.0, 2.0), 32);
    assert_eq!(icon_em_px(13.0, 1.5), 20, "19.5 rounds up");
    assert_eq!(icon_em_px(0.2, 1.0), 1);
    assert_eq!(icon_em_px(9_000.0, 2.0), 1_024);
    for points in [0.0, -16.0, f32::NAN, f32::INFINITY] {
        assert_eq!(icon_em_px(points, 2.0), 0, "{points}");
    }
}

/// The prewarm's icon keys are the ones a paint asks for, each once, after
/// the declared styles' keys; an icon the library lacks is left out, and a
/// list with no style still gives its icons.
#[test]
fn the_glyph_prewarm_gives_the_icons_a_paint_asks_for() {
    let library = library_with(&[&PHOSPHOR]);
    let mut declared = DeclaredStyles::new();
    declared.prewarm_icon(USER_GEAR, IconWeight::Regular, 16.0);
    declared.prewarm_icon(USER_GEAR, IconWeight::Bold, 12.0);
    declared.prewarm_icon(test_icon(0), IconWeight::Regular, 16.0);
    // Rounds to the first's 32 px at 2x.
    declared.prewarm_icon(USER_GEAR, IconWeight::Regular, 16.1);
    let prewarmed = |declared: &DeclaredStyles, scale: f32| {
        let (mut engine, _) = TextEngine::prepared(&library, declared);
        let mut keys = Vec::new();
        engine.prewarm_glyphs(scale, &mut keys);
        let once = keys.len();
        engine.prewarm_glyphs(scale, &mut keys);
        assert_eq!(keys.len(), once, "a second call adds nothing");
        keys
    };
    let asked = |scale: f32| -> Vec<GlyphKey> {
        [(IconWeight::Regular, 16.0), (IconWeight::Bold, 12.0)]
            .map(|(weight, points)| {
                let icon = library.icon(USER_GEAR, weight, icon_em_px(points, scale));
                icon.expect("held").key
            })
            .to_vec()
    };
    for scale in [1.0, 2.0] {
        assert_eq!(prewarmed(&declared, scale), asked(scale), "{scale}");
    }
    for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert_eq!(prewarmed(&declared, scale), [], "no size: {scale}");
    }
    let mut styled = DeclaredStyles::new();
    styled.declare(&TextStyle::default());
    let characters = prewarmed(&styled, 2.0);
    styled.prewarm_icon(USER_GEAR, IconWeight::Regular, 16.0);
    let both = prewarmed(&styled, 2.0);
    let (first, last) = both.split_at(characters.len());
    assert_eq!((first, last), (&characters[..], &asked(2.0)[..1]));
}

/// An icon prewarmed in two weights takes the one its em in device pixels
/// takes: the small weight for 12 points at 1x, the regular at 2x. A
/// weight the set lacks is prewarmed in the nearest it has
/// ([`IconWeight::NEAREST`]), as it is drawn: Regular where the set has
/// it, else Bold.
#[test]
fn the_glyph_prewarm_picks_the_weight_by_device_em() {
    let weights = IconWeights {
        regular: IconWeight::Regular,
        small: IconWeight::Bold,
    };
    let keys = |library: &FontLibrary, id: IconId, scale: f32| {
        let mut declared = DeclaredStyles::new();
        declared.prewarm_icon(id, weights, 12.0);
        let (mut engine, _) = TextEngine::prepared(library, &declared);
        let mut keys = Vec::new();
        engine.prewarm_glyphs(scale, &mut keys);
        keys
    };
    let key =
        |library: &FontLibrary, id, weight, em| library.icon(id, weight, em).expect("held").key;
    let phosphor = library_with(&[&PHOSPHOR]);
    assert_eq!(
        keys(&phosphor, USER_GEAR, 1.0),
        [key(&phosphor, USER_GEAR, IconWeight::Bold, 12)]
    );
    assert_eq!(
        keys(&phosphor, USER_GEAR, 2.0),
        [key(&phosphor, USER_GEAR, IconWeight::Regular, 24)]
    );
    let regular_only = library_with(&[set_of([Some(&IconFace::default()), None, None])]);
    let icon = test_icon(0);
    assert_eq!(
        keys(&regular_only, icon, 1.0),
        [key(&regular_only, icon, IconWeight::Regular, 12)]
    );
    let bold_only = library_with(&[set_of([None, Some(&IconFace::default()), None])]);
    for scale in [1.0, 2.0] {
        let em = icon_em_px(12.0, scale);
        assert_eq!(
            keys(&bold_only, icon, scale),
            [key(&bold_only, icon, IconWeight::Bold, em)],
            "{scale}"
        );
    }
}

/// The committed test face is what the writer writes. To rewrite it after
/// a change to the writer: `KUI_WRITE_TEST_ICONS=1 cargo test -p kui-text
/// the_test_icon_face_is_the_writer_s`.
#[test]
fn the_test_icon_face_is_the_writer_s() {
    let written = IconFace::default().build();
    if std::env::var_os("KUI_WRITE_TEST_ICONS").is_some() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fonts/KuiTestIcons.ttf");
        std::fs::write(path, &written).expect("the fonts folder is writable");
    }
    assert!(
        TEST_FACE == written,
        "fonts/KuiTestIcons.ttf is not what the writer writes"
    );
}

/// The test set other crates use is the committed face's, and it loads.
#[cfg(feature = "testing")]
#[test]
fn the_test_set_loads() {
    let set = &crate::testing::TEST_ICONS;
    let library = library_with(&[set]);
    assert_eq!((set.id, set.codes), (CatalogId::TEST, CODES));
    assert_eq!(set.face(IconWeight::Regular), Some(TEST_FACE));
    assert!(
        library
            .icon(test_icon(3), IconWeight::Regular, 16)
            .is_some()
    );
}

/// What the shipped set's tables add to a library's build and what one
/// lookup costs, in instructions, the least of 20 rounds. A measurement,
/// so ignored: run it with `--ignored --nocapture`.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "a measurement"]
fn icon_table_costs() {
    use kui_counters::cpu::CpuReading;

    let least = |round: &dyn Fn()| {
        (0..20)
            .map(|_| {
                let before = CpuReading::start();
                round();
                CpuReading::end().since(before).thread_instructions
            })
            .min()
            .expect("a round")
    };
    let build = |sets: &[&'static IconSet]| {
        least(&|| {
            std::hint::black_box(library_with(sets));
        })
    };
    let (without, with) = (build(&[]), build(&[&PHOSPHOR]));
    let library = library_with(&[&PHOSPHOR]);
    let lookups = least(&|| {
        for index in 0..PHOSPHOR.codes.len() as u16 {
            let id = IconId {
                set: PHOSPHOR.id,
                index,
            };
            std::hint::black_box(library.icon(std::hint::black_box(id), IconWeight::Bold, 32));
        }
    });
    eprintln!(
        "build: {without} without, {with} with; a lookup: {:.1}",
        lookups as f64 / PHOSPHOR.codes.len() as f64
    );
}
