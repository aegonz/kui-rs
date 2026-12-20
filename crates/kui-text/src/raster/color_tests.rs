//! The colour glyph path: colour outlines come out straight
//! alpha, an sbix record KUI cannot draw fails counted, and on macOS every
//! Apple Color Emoji glyph draws from the strike, record and box KUI picks.

use swash::FontRef;
use swash::scale::StrikeWith;
use swash::scale::image::Content;

use super::*;
use crate::color_glyph::MAX_SIDE;
use crate::color_glyph::tests::{png_header, record, table_of};
use crate::library::tests::{PLEX, TUFFY, bundled};
use crate::{FontLibrary, TextEngine, TextStyle};

/// An OpenType file of `tables`, sorted by tag as readers search them.
pub(super) fn font_file(tables: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut tables = tables.to_vec();
    tables.sort_by_key(|(tag, _)| *tag);
    let count = tables.len() as u16;
    let mut file = Vec::new();
    file.extend_from_slice(&0x0001_0000_u32.to_be_bytes());
    file.extend_from_slice(&count.to_be_bytes());
    file.extend_from_slice(&[0; 6]);
    let mut at = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        file.extend_from_slice(tag);
        file.extend_from_slice(&0_u32.to_be_bytes());
        file.extend_from_slice(&(at as u32).to_be_bytes());
        file.extend_from_slice(&(data.len() as u32).to_be_bytes());
        at += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        file.extend_from_slice(data);
        file.resize(file.len().next_multiple_of(4), 0);
    }
    file
}

/// The tables of the font file `data`.
pub(super) fn tables_of(data: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let be = |at: usize, n: usize| {
        data[at..at + n]
            .iter()
            .fold(0_usize, |v, &b| (v << 8) | usize::from(b))
    };
    (0..be(4, 2))
        .map(|n| {
            let record = 12 + 16 * n;
            let (offset, length) = (be(record + 8, 4), be(record + 12, 4));
            (
                data[record..record + 4].try_into().unwrap(),
                data[offset..offset + length].to_vec(),
            )
        })
        .collect()
}

/// Tuffy with a COLR layer over its `A`: the glyph itself in palette
/// colour 0, R 200 G 100 B 50 at alpha 128.
pub(crate) fn tuffy_with_colr() -> Vec<u8> {
    let a = FontRef::from_index(TUFFY, 0)
        .expect("Tuffy reads")
        .charmap()
        .map('A');
    let mut colr = Vec::new();
    for word in [0_u16, 1] {
        colr.extend_from_slice(&word.to_be_bytes());
    }
    colr.extend_from_slice(&14_u32.to_be_bytes());
    colr.extend_from_slice(&20_u32.to_be_bytes());
    for word in [1_u16, a, 0, 1, a, 0] {
        colr.extend_from_slice(&word.to_be_bytes());
    }
    let mut cpal = Vec::new();
    for word in [0_u16, 1, 1, 1] {
        cpal.extend_from_slice(&word.to_be_bytes());
    }
    cpal.extend_from_slice(&14_u32.to_be_bytes());
    cpal.extend_from_slice(&0_u16.to_be_bytes());
    cpal.extend_from_slice(&[50, 100, 200, 128]);
    let mut tables = tables_of(TUFFY);
    tables.push((*b"COLR", colr));
    tables.push((*b"CPAL", cpal));
    font_file(&tables)
}

/// swash composites colour outlines premultiplied; the rasterizer hands
/// them on straight, as the RGBA texel contract reads them. A COLR face
/// marks its shapes as having colour faces, and its glyphs keep their
/// subpixel bins.
#[test]
fn colour_outlines_come_out_straight_alpha() {
    let library = bundled()
        .font_data(tuffy_with_colr())
        .default_family("Tuffy")
        .build();
    let mut engine = TextEngine::new(&library);
    let shaped = engine
        .shape_style("AAAA", &TextStyle::default().font_size(13.3), None, 1.0)
        .clone();
    assert!(shaped.has_color_faces());
    assert!(
        shaped.glyph_runs()[0]
            .located()
            .any(|(key, _)| key.x_bin() != 0),
        "a colour outline keeps its bins"
    );
    // Large enough for texels the outline covers whole.
    let shaped = engine
        .shape_style("A", &TextStyle::default().font_size(61.0), None, 1.0)
        .clone();
    let (key, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
    let font = engine.font_of(key).expect("the face").clone();
    let mut rasterizer = GlyphRasterizer::new();
    let mut out = RasterImage::new();
    assert_eq!(rasterizer.rasterize_key(&font, key, &mut out), Ok(true));
    assert_eq!(out.0.content, Content::Color);
    let inside = out
        .0
        .data
        .chunks_exact(4)
        .max_by_key(|texel| texel[3])
        .expect("pixels");
    let near = |a: u8, b: u8| a.abs_diff(b) <= 2;
    assert!(
        near(inside[0], 200) && near(inside[1], 100) && near(inside[2], 50) && near(inside[3], 128),
        "straight, not premultiplied (100, 50, 25): {inside:?}"
    );
    assert_eq!(
        rasterizer.ink_box(&font, key),
        box_of(out.0.placement),
        "drawn to measure"
    );
    let plain = crate::library::tests::tuffy();
    let shaped = TextEngine::new(&plain)
        .shape_style("A", &TextStyle::default(), None, 1.0)
        .clone();
    assert!(!shaped.has_color_faces());
}

/// Colour outlines need their palette: COLR without CPAL is a plain face
/// (swash draws it as outlines, coverage).
#[test]
fn colr_without_cpal_is_plain() {
    let tables: Vec<_> = tables_of(&tuffy_with_colr())
        .into_iter()
        .filter(|(tag, _)| tag != b"CPAL")
        .collect();
    let file = font_file(&tables);
    let swash = FontRef::from_index(&file, 0).expect("the file reads");
    assert_eq!(ColorClass::of(&swash), ColorClass::None);
}

/// Only swash's colour outline composite is premultiplied: an image from
/// any other source is handed on as it came.
#[test]
fn only_a_colour_outline_is_un_premultiplied() {
    let premultiplied = vec![100, 50, 25, 128];
    let mut image = SwashImage::new();
    image.content = Content::Color;
    image.data.clone_from(&premultiplied);
    image.source = Source::ColorBitmap(StrikeWith::BestFit);
    straighten(&mut image);
    assert_eq!(image.data, premultiplied, "not a colour outline");
    image.source = Source::ColorOutline(0);
    straighten(&mut image);
    assert_eq!(image.data, [199, 100, 50, 128]);
}

/// The un-premultiply on its own: rounded, and a clear texel all zero.
#[test]
fn unpremultiply_divides_by_alpha() {
    let mut texels = [100, 50, 25, 128, 9, 9, 9, 0, 255, 0, 0, 255, 1, 0, 0, 2];
    unpremultiply(&mut texels);
    assert_eq!(
        texels,
        [199, 100, 50, 128, 0, 0, 0, 0, 255, 0, 0, 255, 128, 0, 0, 2]
    );
}

/// An sbix face of one 20 ppem strike (`color_glyph`'s test table): a
/// `dupe` of a `flip` fails, counted; a `flip` of a PNG is found mirrored,
/// placed by its own (16-bit) origin since the face is not Apple's; a
/// glyph with no record has no strike.
#[test]
fn an_sbix_record_past_one_level_fails() {
    let mut maxp = 0x0000_5000_u32.to_be_bytes().to_vec();
    maxp.extend_from_slice(&crate::color_glyph::tests::TABLE_GLYPHS.to_be_bytes());
    let file = font_file(&[
        (*b"maxp", maxp),
        (*b"sbix", crate::color_glyph::tests::table()),
    ]);
    let swash = FontRef::from_index(&file, 0).expect("the file reads");
    assert_eq!(ColorClass::of(&swash), ColorClass::Bitmap);
    let face = BitmapFace {
        key: swash.key,
        sbix: true,
        apple: false,
    };
    let bitmaps = ColorBitmaps::default();
    assert!(matches!(
        bitmaps.find(face, &swash, 3, 20.0),
        Some(Err(ColorFailed))
    ));
    assert!(bitmaps.find(face, &swash, 0, 20.0).is_none(), "no record");
    let Some(Ok(found)) = bitmaps.find(face, &swash, 2, 13.0) else {
        panic!("a flip of a PNG is found");
    };
    assert_eq!(
        (found.strike, found.ppem, found.anchor),
        (0, 20, Anchor::Origin)
    );
    let FoundImage::Sbix(record) = found.image else {
        panic!("an sbix record");
    };
    assert_eq!((record.image_glyph, record.flip), (1, true));
    let Some(Ok(png)) = bitmaps.find(face, &swash, 1, 20.0) else {
        panic!("a PNG is found");
    };
    assert_eq!(png.image.origin(), [300, -4]);
    // Apple's face centres an image whose origin offsets are 0 and places
    // any other by its offsets.
    let apple = BitmapFace {
        apple: true,
        ..face
    };
    let found = |glyph| match bitmaps.find(apple, &swash, glyph, 20.0) {
        Some(Ok(found)) => found.anchor,
        _ => panic!("glyph {glyph} is found"),
    };
    assert_eq!(found(1), Anchor::Origin, "origin (300, -4)");
    assert_eq!(
        found(2),
        Anchor::apple(APPLE_EMOJI_SIDE_EM),
        "a flip, origin (0, 0)"
    );
}

/// A PNG of `w` × `h` texels, `texel(x, y)` each, 8 bits a channel RGBA,
/// stored (not compressed), every chunk's CRC right: png checks them.
fn png(w: u32, h: u32, texel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    super::color_corpus::rgba8(w, h, texel)
}

/// Tuffy's glyph for `ch`.
pub(super) fn tuffy_glyph(ch: char) -> u16 {
    FontRef::from_index(TUFFY, 0)
        .expect("Tuffy reads")
        .charmap()
        .map(ch)
}

/// An sbix table over Tuffy's glyphs, one 20 ppem strike: `records` by
/// character, every other glyph without one.
pub(super) fn tuffy_sbix(records: &[(char, Vec<u8>)]) -> Vec<u8> {
    let count = FontRef::from_index(TUFFY, 0)
        .expect("Tuffy reads")
        .metrics(&[])
        .glyph_count;
    let mut by_glyph = vec![Vec::new(); usize::from(count)];
    for (ch, record) in records {
        by_glyph[usize::from(tuffy_glyph(*ch))].clone_from(record);
    }
    table_of(&by_glyph)
}

/// Opaque red in the left half, opaque blue in the right.
pub(super) const RED: [u8; 4] = [255, 0, 0, 255];
pub(super) const BLUE: [u8; 4] = [0, 0, 255, 255];
pub(super) fn red_blue(w: u32, h: u32) -> Vec<u8> {
    png(w, h, |x, _| if x < w / 2 { RED } else { BLUE })
}

/// What drawing `ch` at `size` px in the only face of `library` gives:
/// the rasterizer's answer, its ink box and its image.
pub(super) fn draw(
    library: &FontLibrary,
    ch: char,
    size: f32,
) -> (Result<bool, ColorFailed>, Option<[i32; 4]>, RasterImage) {
    let mut engine = TextEngine::new(library);
    let shaped = engine
        .shape_style(
            &ch.to_string(),
            &TextStyle::default().font_size(size),
            None,
            1.0,
        )
        .clone();
    let (key, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
    let font = engine.font_of(key).expect("the face").clone();
    let mut rasterizer = GlyphRasterizer::new();
    let mut out = RasterImage::new();
    let drawn = rasterizer.rasterize_key(&font, key, &mut out);
    (drawn, rasterizer.ink_box(&font, key), out)
}

/// The image's texels, four bytes each.
pub(super) fn texels(out: &RasterImage) -> Vec<[u8; 4]> {
    out.0
        .data
        .chunks_exact(4)
        .map(|t| [t[0], t[1], t[2], t[3]])
        .collect()
}

/// A synthetic sbix face (Tuffy with one 20 ppem strike) through the
/// rasterizer's own entry points, on every platform. A PNG draws at its
/// strike's size as decoded, and at half by the resampler; a `flip`
/// mirrors it, placed by its own origin; a `dupe` is placed by its
/// target's; a 16-bit PNG draws as 8 (KUI decodes every depth the PNG
/// spec allows). A header-only PNG fails, counted, at its decode but has
/// its box (the box needs none), unless that box is past [`MAX_SIDE`] at
/// the drawn size (600 px drawn twice its strike's size); a `jpg ` and a
/// `dupe` of a `flip` fail and have none. A glyph with no record draws
/// its outline.
#[test]
fn an_sbix_face_draws_through_the_rasterizer() {
    let file = font_file(&{
        let mut tables = tables_of(TUFFY);
        tables.push((
            *b"sbix",
            tuffy_sbix(&[
                ('A', record([2, -2], b"png ", &red_blue(4, 4))),
                ('B', record([0, 0], b"png ", &png_header(4, 4, 8))),
                ('C', record([0, 0], b"jpg ", &[0xff, 0xd8, 0xff])),
                (
                    'D',
                    record([0, 0], b"dupe", &tuffy_glyph('F').to_be_bytes()),
                ),
                (
                    'E',
                    record(
                        [0, 0],
                        b"png ",
                        &super::color_corpus::rgba16(4, 4, |x, _| {
                            if x < 2 {
                                [0xffff, 0, 0, 0xffff]
                            } else {
                                [0, 0, 0xffff, 0xffff]
                            }
                        }),
                    ),
                ),
                (
                    'F',
                    record([0, 0], b"flip", &tuffy_glyph('A').to_be_bytes()),
                ),
                (
                    'G',
                    record([5, 5], b"dupe", &tuffy_glyph('A').to_be_bytes()),
                ),
                ('I', record([0, 0], b"png ", &png_header(600, 600, 8))),
            ]),
        ));
        tables
    });
    let library = bundled().font_data(file).default_family("Tuffy").build();
    let shaped = TextEngine::new(&library)
        .shape_style("A", &TextStyle::default(), None, 1.0)
        .clone();
    assert!(shaped.has_color_faces());

    let (drawn, ink, out) = draw(&library, 'A', 20.0);
    assert_eq!(drawn, Ok(true));
    assert_eq!(out.0.content, Content::Color);
    assert_eq!(ink, Some([2, -2, 6, 2]), "by its origin (2, -2)");
    assert_eq!(ink, box_of(out.0.placement));
    assert_eq!(texels(&out), [RED, RED, BLUE, BLUE].repeat(4));

    let (drawn, ink, out) = draw(&library, 'A', 10.0);
    assert_eq!(drawn, Ok(true));
    assert_eq!(ink, Some([1, -1, 3, 1]));
    assert_eq!(ink, box_of(out.0.placement));
    assert_eq!(texels(&out), [RED, BLUE].repeat(2), "resampled to half");

    let (drawn, ink, out) = draw(&library, 'F', 20.0);
    assert_eq!(drawn, Ok(true));
    assert_eq!(ink, Some([0, -4, 4, 0]), "a flip, by its own origin");
    assert_eq!(texels(&out), [BLUE, BLUE, RED, RED].repeat(4));

    let (drawn, ink, out) = draw(&library, 'G', 20.0);
    assert_eq!(drawn, Ok(true));
    assert_eq!(ink, Some([2, -2, 6, 2]), "a dupe, by its target's origin");
    assert_eq!(texels(&out), [RED, RED, BLUE, BLUE].repeat(4));

    let (drawn, ink, out) = draw(&library, 'B', 20.0);
    assert_eq!(drawn, Err(ColorFailed), "a PNG that does not decode");
    assert!(out.0.data.is_empty());
    assert_eq!(ink, Some([0, -4, 4, 0]), "its box, from the record");

    let (drawn, ink, out) = draw(&library, 'E', 20.0);
    assert_eq!(drawn, Ok(true), "16 bits a channel");
    assert_eq!(ink, Some([0, -4, 4, 0]));
    assert_eq!(texels(&out), [RED, RED, BLUE, BLUE].repeat(4));

    for ch in ['C', 'D'] {
        let (drawn, ink, _) = draw(&library, ch, 20.0);
        assert_eq!((drawn, ink), (Err(ColorFailed), None), "{ch}");
    }

    let (drawn, ink, _) = draw(&library, 'I', 20.0);
    assert_eq!(drawn, Err(ColorFailed), "a PNG that does not decode");
    assert_eq!(ink, Some([0, -600, 600, 0]), "anchor: its box at 20 px");
    // The decode fails at either size; only the box tells the bound.
    let (drawn, ink, _) = draw(&library, 'I', 40.0);
    assert_eq!((drawn, ink), (Err(ColorFailed), None), "a box of 1200 px");

    let (drawn, ink, out) = draw(&library, 'H', 20.0);
    assert_eq!(drawn, Ok(true));
    assert_eq!(out.0.content, Content::Mask, "no record: its outline");
    assert!(matches!(out.0.source, Source::Outline));
    assert_eq!(ink, box_of(out.0.placement));
}

/// The [`FAILED_STRIKES`] glyphs of [`struck_library`] whose PNGs do not
/// decode.
const FAILING: [char; FAILED_STRIKES] = [
    'B', 'D', 'E', 'F', 'G', 'I', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q', 'R', 'S',
];

/// Tuffy with one 20 ppem sbix strike: `A` a PNG that draws, each of
/// [`FAILING`] a PNG that does not decode (a header only), `C` a `jpg `
/// record, refused before any decode; `H` has none (its outline).
fn struck_library() -> FontLibrary {
    let file = font_file(&{
        let mut tables = tables_of(TUFFY);
        let mut records = vec![
            ('A', record([0, 0], b"png ", &red_blue(4, 4))),
            ('C', record([0, 0], b"jpg ", &[0xff, 0xd8, 0xff])),
        ];
        records.extend(
            FAILING
                .iter()
                .map(|&ch| (ch, record([0, 0], b"png ", &png_header(4, 4, 8)))),
        );
        tables.push((*b"sbix", tuffy_sbix(&records)));
        tables
    });
    bundled().font_data(file).default_family("Tuffy").build()
}

/// `ch` at `size` px drawn by `rasterizer` from `engine`'s face, which
/// stays loaded across draws (a face's strikes are by its loaded key).
fn draw_with(
    engine: &mut TextEngine,
    rasterizer: &mut GlyphRasterizer,
    ch: char,
    size: f32,
) -> Result<bool, ColorFailed> {
    let shaped = engine
        .shape_style(
            &ch.to_string(),
            &TextStyle::default().font_size(size),
            None,
            1.0,
        )
        .clone();
    let (key, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
    let font = engine.font_of(key).expect("the face").clone();
    rasterizer.rasterize_key(&font, key, &mut RasterImage::new())
}

/// A face sixteen of whose images do not decode, each fast, is spent
/// (F-783, [`FAILED_STRIKES`]): fifteen leave it drawing (a damaged but
/// honest face keeps its other glyphs), the sixteenth spends it. Its
/// colour glyphs then fail with nothing decoded, its outline glyphs still
/// draw, and a new rasterizer draws it afresh. An image that did not
/// decode fails at once when asked again, at any size, with no new
/// strike; a record refused before any decode is no strike.
#[test]
fn a_face_sixteen_of_whose_images_do_not_decode_is_spent() {
    let library = struck_library();
    let mut engine = TextEngine::new(&library);
    let mut rasterizer = GlyphRasterizer::new();
    let mut draw =
        |rasterizer: &mut GlyphRasterizer, ch, size| draw_with(&mut engine, rasterizer, ch, size);
    assert_eq!(draw(&mut rasterizer, 'A', 20.0), Ok(true));
    assert_eq!(
        draw(&mut rasterizer, 'B', 20.0),
        Err(ColorFailed),
        "strike 1"
    );
    for size in [13.0, 20.0, 40.0] {
        assert_eq!(draw(&mut rasterizer, 'B', size), Err(ColorFailed));
    }
    for _ in 0..4 {
        assert_eq!(draw(&mut rasterizer, 'C', 20.0), Err(ColorFailed));
    }
    assert_eq!(
        (rasterizer.color.decodes, rasterizer.color.struck.len()),
        (2, 1),
        "`B` decoded once, `C` never: one strike"
    );
    let (last, before) = FAILING[1..].split_last().expect("sixteen");
    for (at, &ch) in before.iter().enumerate() {
        assert_eq!(
            draw(&mut rasterizer, ch, 20.0),
            Err(ColorFailed),
            "strike {}",
            at + 2
        );
    }
    assert_eq!(
        draw(&mut rasterizer, 'A', 13.0),
        Ok(true),
        "fifteen failed strikes: drawn"
    );
    assert_eq!(
        draw(&mut rasterizer, *last, 20.0),
        Err(ColorFailed),
        "strike 16"
    );
    assert!(
        rasterizer.color.struck.iter().all(|struck| !struck.slow),
        "each a failed strike, none slow"
    );
    let decodes = rasterizer.color.decodes;
    assert_eq!(draw(&mut rasterizer, 'A', 20.0), Err(ColorFailed), "spent");
    assert_eq!(rasterizer.color.decodes, decodes, "nothing decoded");
    assert_eq!(
        draw(&mut rasterizer, 'H', 20.0),
        Ok(true),
        "its outline glyph"
    );
    let mut fresh = GlyphRasterizer::new();
    assert_eq!(draw(&mut fresh, 'A', 20.0), Ok(true), "a new rasterizer");
}

/// A slow decode strikes its face though it draws, each one: three, and
/// the face is spent (the threshold set to 0, so every decode is timed
/// and slow).
#[test]
fn slow_decodes_spend_a_face() {
    let library = struck_library();
    let mut engine = TextEngine::new(&library);
    let mut rasterizer = GlyphRasterizer::with_decode_clock(thread_cpu);
    rasterizer.color.slow_decode = Some(Duration::ZERO);
    for strike in 1..=3 {
        assert_eq!(
            draw_with(&mut engine, &mut rasterizer, 'A', 20.0),
            Ok(true),
            "slow {strike}, drawn"
        );
    }
    assert_eq!(
        draw_with(&mut engine, &mut rasterizer, 'A', 20.0),
        Err(ColorFailed)
    );
    assert_eq!(rasterizer.color.decodes, 3);
}

/// A slow decode that fails counts as slow (F-783, [`SLOW_STRIKES`]): three
/// failing images decoded slowly spend a face, though sixteen fast ones
/// would be needed. Each fails at once when asked again, with no decode
/// (the threshold set to 0, so every decode is timed and slow).
#[test]
fn slow_failing_decodes_spend_a_face_at_three() {
    let library = struck_library();
    let mut engine = TextEngine::new(&library);
    let mut rasterizer = GlyphRasterizer::with_decode_clock(thread_cpu);
    rasterizer.color.slow_decode = Some(Duration::ZERO);
    let mut draw =
        |rasterizer: &mut GlyphRasterizer, ch| draw_with(&mut engine, rasterizer, ch, 20.0);
    for (at, &ch) in FAILING[..3].iter().enumerate() {
        assert_eq!(
            draw(&mut rasterizer, ch),
            Err(ColorFailed),
            "slow failure {}",
            at + 1
        );
        assert_eq!(draw(&mut rasterizer, ch), Err(ColorFailed), "asked again");
        assert_eq!(
            rasterizer.color.decodes,
            at as u32 + 1,
            "no decode asked again"
        );
    }
    assert!(rasterizer.color.struck.iter().all(|struck| struck.slow));
    assert_eq!(draw(&mut rasterizer, 'A'), Err(ColorFailed), "spent");
    assert_eq!(rasterizer.color.decodes, 3, "nothing decoded");
}

/// The two bounds count apart (F-783): two slow decodes that drew and
/// fifteen fast failures leave a face drawing; a third slow decode spends
/// it.
#[test]
fn slow_and_failed_strikes_count_apart() {
    let library = struck_library();
    let mut engine = TextEngine::new(&library);
    let mut rasterizer = GlyphRasterizer::with_decode_clock(thread_cpu);
    let mut draw =
        |rasterizer: &mut GlyphRasterizer, ch| draw_with(&mut engine, rasterizer, ch, 20.0);
    rasterizer.color.slow_decode = Some(Duration::ZERO);
    for strike in 1..=2 {
        assert_eq!(draw(&mut rasterizer, 'A'), Ok(true), "slow {strike}, drawn");
    }
    rasterizer.color.slow_decode = None;
    for &ch in &FAILING[..FAILED_STRIKES - 1] {
        assert_eq!(draw(&mut rasterizer, ch), Err(ColorFailed));
    }
    assert_eq!(
        draw(&mut rasterizer, 'A'),
        Ok(true),
        "two slow and fifteen failed: drawn"
    );
    rasterizer.color.slow_decode = Some(Duration::ZERO);
    assert_eq!(draw(&mut rasterizer, 'A'), Ok(true), "slow 3, drawn");
    assert_eq!(draw(&mut rasterizer, 'A'), Err(ColorFailed), "spent");
}

/// At the real thresholds: a 160 × 160 PNG (under [`TIMED_TEXELS`])
/// padded to 200 KB with empty deflate blocks decodes, slowly, in tens of
/// milliseconds of CPU (about 150 ms a MiB): it is timed by its bytes, and
/// three such decodes spend its face.
#[test]
fn a_long_png_s_slow_decodes_spend_its_face_at_the_real_threshold() {
    let png = super::color_corpus::empty_blocks_png([160; 2], 16, 200_000);
    assert!(
        png.len() >= TIMED_BYTES && 160 * 160 < TIMED_TEXELS,
        "anchor"
    );
    let file = font_file(&{
        let mut tables = tables_of(TUFFY);
        tables.push((
            *b"sbix",
            tuffy_sbix(&[('A', record([0, 0], b"png ", &png))]),
        ));
        tables
    });
    let library = bundled().font_data(file).default_family("Tuffy").build();
    let mut engine = TextEngine::new(&library);
    let mut rasterizer = GlyphRasterizer::with_decode_clock(thread_cpu);
    for strike in 1..=3 {
        assert_eq!(
            draw_with(&mut engine, &mut rasterizer, 'A', 20.0),
            Ok(true),
            "slow {strike}, drawn"
        );
    }
    assert_eq!(
        draw_with(&mut engine, &mut rasterizer, 'A', 20.0),
        Err(ColorFailed),
        "spent"
    );
}

/// At the real thresholds, a slow decode that fails counts as slow
/// (F-783): the long PNG above, its header claiming one row more than its
/// data holds, fails only after its empty blocks, in tens of milliseconds
/// of CPU. Three such images spend their face, where sixteen fast
/// failures would be needed.
#[test]
fn a_long_png_s_slow_failures_spend_its_face_at_the_real_threshold() {
    let png = super::color_corpus::short_empty_blocks_png([160; 2], 16, 200_000);
    assert!(
        png.len() >= TIMED_BYTES && 160 * 161 < TIMED_TEXELS,
        "anchor"
    );
    let file = font_file(&{
        let mut tables = tables_of(TUFFY);
        let mut records = vec![('A', record([0, 0], b"png ", &red_blue(4, 4)))];
        records.extend(
            FAILING[..3]
                .iter()
                .map(|&ch| (ch, record([0, 0], b"png ", &png))),
        );
        tables.push((*b"sbix", tuffy_sbix(&records)));
        tables
    });
    let library = bundled().font_data(file).default_family("Tuffy").build();
    let mut engine = TextEngine::new(&library);
    let mut rasterizer = GlyphRasterizer::with_decode_clock(thread_cpu);
    let mut draw =
        |rasterizer: &mut GlyphRasterizer, ch| draw_with(&mut engine, rasterizer, ch, 20.0);
    assert_eq!(draw(&mut rasterizer, 'A'), Ok(true), "anchor: drawn");
    for (at, &ch) in FAILING[..3].iter().enumerate() {
        assert_eq!(
            draw(&mut rasterizer, ch),
            Err(ColorFailed),
            "slow failure {}",
            at + 1
        );
    }
    assert!(
        rasterizer
            .color
            .struck
            .iter()
            .all(|struck| struck.slow && struck.failed.is_some()),
        "each slow and failed"
    );
    assert_eq!(draw(&mut rasterizer, 'A'), Err(ColorFailed), "spent");
}

/// A face whose colour bitmaps draw, fast, never strikes: 300 glyphs at
/// the real threshold leave nothing struck.
#[test]
fn a_face_that_draws_fast_never_strikes() {
    let library = struck_library();
    let mut engine = TextEngine::new(&library);
    let mut rasterizer = GlyphRasterizer::with_decode_clock(thread_cpu);
    for _ in 0..300 {
        assert_eq!(draw_with(&mut engine, &mut rasterizer, 'A', 20.0), Ok(true));
    }
    assert!(rasterizer.color.struck.is_empty());
    assert_eq!(rasterizer.color.decodes, 300);
}

/// A spent face's glyph with no image (a raw CBDT bitmap with a side of
/// 0) still draws nothing, not a failure (the face spent by three slow
/// failures).
#[test]
fn a_spent_face_s_glyph_with_no_image_draws_nothing() {
    let failing = || small_image(17, 4, 4, &png_header(4, 4, 8));
    let (cblc, cbdt) = cbdt_tables(&[
        (20, 8, 'A', 1, small_image(1, 0, 4, &[])),
        (20, 32, 'B', 17, failing()),
        (20, 32, 'D', 17, failing()),
        (20, 32, 'E', 17, failing()),
    ]);
    let mut tables = tables_of(TUFFY);
    tables.push((*b"CBLC", cblc));
    tables.push((*b"CBDT", cbdt));
    let library = bundled()
        .font_data(font_file(&tables))
        .default_family("Tuffy")
        .build();
    let mut engine = TextEngine::new(&library);
    let mut rasterizer = GlyphRasterizer::with_decode_clock(thread_cpu);
    // Every decode slow: the three failures spend the face.
    rasterizer.color.slow_decode = Some(Duration::ZERO);
    let mut draw = |ch| draw_with(&mut engine, &mut rasterizer, ch, 20.0);
    assert_eq!(draw('A'), Ok(false), "anchor: no image, nothing drawn");
    for ch in ['B', 'D', 'E'] {
        assert_eq!(draw(ch), Err(ColorFailed));
    }
    assert_eq!(draw('B'), Err(ColorFailed));
    assert_eq!(draw('A'), Ok(false), "spent, and still nothing drawn");
    assert_eq!(rasterizer.color.struck.len(), 3, "anchor: spent");
}

/// This thread's CPU time, as the host reads it for a raster thread
/// (`kui_host::app::ui_thread::thread_cpu_time`, whose own test holds that
/// it leaves out waits): the clock a timed test hands its rasterizer, and
/// the CPU time a bounded corpus case reads.
#[cfg(target_os = "macos")]
pub(super) fn thread_cpu() -> Option<Duration> {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable timespec for the call.
    let read = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut now) };
    let secs = u64::try_from(now.tv_sec).ok()?;
    let nanos = u32::try_from(now.tv_nsec).ok()?;
    (read == 0).then(|| Duration::new(secs, nanos))
}

/// Elsewhere, the wall clock since the first read.
#[cfg(not(target_os = "macos"))]
pub(super) fn thread_cpu() -> Option<Duration> {
    static FROM: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    Some(FROM.get_or_init(std::time::Instant::now).elapsed())
}

/// A rasterizer with no clock times no decode (F-783): with every timed
/// decode slow, a face's colour bitmaps draw on and nothing strikes, while
/// one given a clock is spent at the third.
#[test]
fn a_rasterizer_with_no_clock_times_nothing() {
    let library = struck_library();
    let mut engine = TextEngine::new(&library);
    let mut rasterizer = GlyphRasterizer::new();
    rasterizer.color.slow_decode = Some(Duration::ZERO);
    for _ in 0..4 {
        assert_eq!(draw_with(&mut engine, &mut rasterizer, 'A', 20.0), Ok(true));
    }
    assert!(rasterizer.color.struck.is_empty(), "nothing timed");
    let mut timed = GlyphRasterizer::with_decode_clock(thread_cpu);
    timed.color.slow_decode = Some(Duration::ZERO);
    for _ in 0..3 {
        assert_eq!(draw_with(&mut engine, &mut timed, 'A', 20.0), Ok(true));
    }
    assert_eq!(
        draw_with(&mut engine, &mut timed, 'A', 20.0),
        Err(ColorFailed),
        "anchor: a clock spends it"
    );
}

/// A clock that gives no reading times nothing (a host with no thread
/// CPU clock): its decodes strike only by failing.
#[test]
fn a_clock_with_no_reading_times_nothing() {
    let library = struck_library();
    let mut engine = TextEngine::new(&library);
    let mut rasterizer = GlyphRasterizer::with_decode_clock(|| None);
    rasterizer.color.slow_decode = Some(Duration::ZERO);
    for _ in 0..4 {
        assert_eq!(draw_with(&mut engine, &mut rasterizer, 'A', 20.0), Ok(true));
    }
    assert!(rasterizer.color.struck.is_empty());
}

/// One rasterizer handed faces of two libraries keeps their facts apart:
/// the two faces share a fontdb id (each the first in its own database),
/// so facts keyed by it would draw the sbix face's `A` as the plain one's
/// outline.
#[test]
fn a_rasterizer_keeps_two_libraries_faces_apart() {
    let mut tables = tables_of(TUFFY);
    tables.push((
        *b"sbix",
        tuffy_sbix(&[('A', record([0, 0], b"png ", &red_blue(4, 4)))]),
    ));
    let plain = crate::library::tests::tuffy();
    let sbix = bundled()
        .font_data(font_file(&tables))
        .default_family("Tuffy")
        .build();
    let mut rasterizer = GlyphRasterizer::new();
    let mut out = RasterImage::new();
    let mut ids = Vec::new();
    for (library, content) in [(&plain, Content::Mask), (&sbix, Content::Color)] {
        let mut engine = TextEngine::new(library);
        let shaped = engine
            .shape_style("A", &TextStyle::default().font_size(20.0), None, 1.0)
            .clone();
        let (key, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
        let font = engine.font_of(key).expect("the face").clone();
        ids.push(font.0.id());
        assert_eq!(rasterizer.rasterize_key(&font, key, &mut out), Ok(true));
        assert_eq!(out.0.content, content);
    }
    assert_eq!(ids[0], ids[1], "the same fontdb id");
}

/// A face with colour outlines and an sbix strike draws its glyphs from
/// COLR or their outlines, never its bitmaps: swash's colour bitmap path
/// is not asked (the COLR and bitmap hybrid limit).
#[test]
fn a_colr_face_s_bitmaps_draw_nothing() {
    let mut tables = tables_of(&tuffy_with_colr());
    tables.push((
        *b"sbix",
        tuffy_sbix(&[('B', record([0, 0], b"png ", &red_blue(4, 4)))]),
    ));
    let library = bundled()
        .font_data(font_file(&tables))
        .default_family("Tuffy")
        .build();
    let (drawn, ink, out) = draw(&library, 'B', 20.0);
    assert_eq!(drawn, Ok(true));
    assert_eq!(out.0.content, Content::Mask);
    assert!(
        matches!(out.0.source, Source::Outline),
        "its outline, not its PNG"
    );
    assert_eq!(ink, box_of(out.0.placement));
    let (drawn, _, out) = draw(&library, 'A', 20.0);
    assert_eq!(drawn, Ok(true));
    assert!(matches!(out.0.source, Source::ColorOutline(0)));
}

/// One CBLC strike of [`cbdt_tables`]: ppem, bit depth, the glyph it holds
/// alone, its image format and image (metrics and data, as CBDT holds it).
pub(super) type CbdtStrike = (u8, u8, char, u16, Vec<u8>);

/// CBLC and CBDT tables over Tuffy's glyphs: each strike one index
/// subtable of format 1 over its glyph.
pub(super) fn cbdt_tables(strikes: &[CbdtStrike]) -> (Vec<u8>, Vec<u8>) {
    let mut cbdt = vec![0, 3, 0, 0];
    let mut cblc = Vec::new();
    cblc.extend_from_slice(&3u16.to_be_bytes());
    cblc.extend_from_slice(&0u16.to_be_bytes());
    cblc.extend_from_slice(&(strikes.len() as u32).to_be_bytes());
    let mut arrays = Vec::new();
    let mut at = 8 + 48 * strikes.len();
    for (ppem, depth, ch, format, image) in strikes {
        let glyph = tuffy_glyph(*ch);
        let mut array = Vec::new();
        array.extend_from_slice(&glyph.to_be_bytes());
        array.extend_from_slice(&glyph.to_be_bytes());
        array.extend_from_slice(&8u32.to_be_bytes());
        array.extend_from_slice(&1u16.to_be_bytes());
        array.extend_from_slice(&format.to_be_bytes());
        array.extend_from_slice(&(cbdt.len() as u32).to_be_bytes());
        array.extend_from_slice(&0u32.to_be_bytes());
        array.extend_from_slice(&(image.len() as u32).to_be_bytes());
        cblc.extend_from_slice(&(at as u32).to_be_bytes());
        cblc.extend_from_slice(&(array.len() as u32).to_be_bytes());
        cblc.extend_from_slice(&1u32.to_be_bytes());
        cblc.extend_from_slice(&[0; 28]);
        cblc.extend_from_slice(&glyph.to_be_bytes());
        cblc.extend_from_slice(&glyph.to_be_bytes());
        cblc.extend_from_slice(&[*ppem, *ppem, *depth, 1]);
        at += array.len();
        arrays.extend_from_slice(&array);
        cbdt.extend_from_slice(image);
    }
    cblc.extend_from_slice(&arrays);
    (cblc, cbdt)
}

/// A CBDT image of `w` × `h` with small metrics: bearings x 1, y 3 (y up),
/// then `data` (format 1: bytes; format 17: a PNG's length and the PNG).
pub(super) fn small_image(format: u16, w: u8, h: u8, data: &[u8]) -> Vec<u8> {
    let mut image = vec![h, w, 1, 3, w];
    if format == 17 {
        image.extend_from_slice(&(data.len() as u32).to_be_bytes());
    }
    image.extend_from_slice(data);
    image
}

/// A synthetic CBDT face (Tuffy with CBLC and CBDT) through the
/// rasterizer: an 8-bit strike's raw bitmap draws as coverage, as swash
/// drew it before KUI's path, at its size and at half; a 32-bit strike's
/// PNG draws in colour; a raw bitmap in a 32-bit strike and a PNG in an
/// 8-bit one fail, counted, with no box. A PNG past [`MAX_SIDE`] is
/// refused at its header, before any decode, even where its box would be
/// drawable; one within it is refused, with no box, where its box at the
/// drawn size is past [`MAX_SIDE`].
#[test]
fn a_cbdt_face_draws_through_the_rasterizer() {
    let ramp: Vec<u8> = [0, 85, 170, 255].repeat(4);
    let (cblc, cbdt) = cbdt_tables(&[
        (20, 8, 'A', 1, small_image(1, 4, 4, &ramp)),
        (20, 32, 'B', 1, small_image(1, 2, 2, &[255; 16])),
        (20, 32, 'C', 17, small_image(17, 4, 4, &red_blue(4, 4))),
        (20, 8, 'D', 17, small_image(17, 4, 4, &red_blue(4, 4))),
        (
            20,
            32,
            'E',
            17,
            small_image(17, 255, 1, &red_blue(MAX_SIDE + 1, 1)),
        ),
        (20, 32, 'F', 17, small_image(17, 255, 1, &red_blue(600, 1))),
    ]);
    let mut tables = tables_of(TUFFY);
    tables.push((*b"CBLC", cblc));
    tables.push((*b"CBDT", cbdt));
    let library = bundled()
        .font_data(font_file(&tables))
        .default_family("Tuffy")
        .build();

    let (drawn, ink, out) = draw(&library, 'A', 20.0);
    assert_eq!(drawn, Ok(true));
    assert_eq!(out.0.content, Content::Mask, "coverage");
    assert_eq!(out.0.data, ramp);
    // Bearings x 1, y 3 (y up): the box's top-left is (1, -3).
    assert_eq!(ink, Some([1, -3, 5, 1]));
    assert_eq!(ink, box_of(out.0.placement));

    let (drawn, ink, out) = draw(&library, 'A', 10.0);
    assert_eq!(drawn, Ok(true));
    assert_eq!(out.0.content, Content::Mask);
    assert_eq!(ink, box_of(out.0.placement));
    assert_eq!(out.0.data.len(), 4);
    for (got, want) in out.0.data.iter().zip([43, 213, 43, 213]) {
        assert!(got.abs_diff(want) <= 1, "{:?}", out.0.data);
    }

    let (drawn, ink, out) = draw(&library, 'C', 20.0);
    assert_eq!(drawn, Ok(true));
    assert_eq!(out.0.content, Content::Color);
    assert_eq!(ink, Some([1, -3, 5, 1]));
    assert_eq!(texels(&out), [RED, RED, BLUE, BLUE].repeat(4));

    for ch in ['B', 'D'] {
        let (drawn, ink, _) = draw(&library, ch, 20.0);
        assert_eq!((drawn, ink), (Err(ColorFailed), None), "{ch}");
    }
    // 1025 × 1 at 20 ppem drawn at 10 px is a box of 513 × 1.
    let (drawn, ink, _) = draw(&library, 'E', 10.0);
    assert_eq!((drawn, ink), (Err(ColorFailed), None), "past MAX_SIDE");
    // 600 × 1 at 20 ppem draws at 20 px, and is a box of 1200 × 2 at 40.
    let (drawn, ink, _) = draw(&library, 'F', 20.0);
    assert_eq!(drawn, Ok(true));
    assert_eq!(ink.map(|[left, _, right, _]| right - left), Some(600));
    let (drawn, ink, _) = draw(&library, 'F', 40.0);
    assert_eq!(
        (drawn, ink),
        (Err(ColorFailed), None),
        "a box past MAX_SIDE"
    );
}

/// IBM Plex Sans, plain, and a synthetic sbix Tuffy (one 20 ppem strike,
/// a PNG for 'ɐ'), which only fallback reaches: U+0250 is in Tuffy and
/// not in Plex.
fn plain_and_bitmap_library() -> FontLibrary {
    let file = font_file(&{
        let mut tables = tables_of(TUFFY);
        tables.push((
            *b"sbix",
            tuffy_sbix(&[('ɐ', record([0, 0], b"png ", &red_blue(4, 4)))]),
        ));
        tables
    });
    bundled()
        .font_data(PLEX)
        .font_data(file)
        .default_family("IBM Plex Sans")
        .build()
}

/// The face index `engine` shapes `text`'s first glyph from.
fn face_of(engine: &mut TextEngine, text: &str, style: &TextStyle) -> u16 {
    let shaped = engine.shape_style(text, style, None, 1.0).clone();
    let (key, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
    key.face_index()
}

/// In a line that mixes a plain face and a colour bitmap face, only the
/// bitmap face's glyphs go on whole pixels (x bin 0, at the pen's nearest
/// pixel); the plain glyphs keep their subpixel bins. On every platform
/// (the Apple Color Emoji case is macOS-only).
#[test]
fn only_the_bitmap_face_s_glyphs_are_snapped_on_every_platform() {
    let library = plain_and_bitmap_library();
    let mut engine = TextEngine::new(&library);
    let style = TextStyle::default().font_size(13.3);
    let bitmap = face_of(&mut engine, "ɐ", &style);
    assert_ne!(
        bitmap,
        face_of(&mut engine, "a", &style),
        "anchor: 'ɐ' falls back to the bitmap face"
    );
    let shaped = engine
        .shape_style("aaaaɐaaaaɐaaaa", &style, None, 1.0)
        .clone();
    let mut fonts = library.font_system();
    let buffer = crate::TextBuffer::with_flags(
        &mut fonts,
        "aaaaɐaaaaɐaaaa",
        &style,
        None,
        hinting(1.0, style.font_size),
    );
    let (mut snapped, mut off_pixel, mut plain_bins) = (0, 0, Vec::new());
    for (run, cosmic_run) in shaped
        .glyph_runs()
        .iter()
        .zip(buffer.buffer().layout_runs())
    {
        for ((glyph, (key, [x, _])), cosmic) in run
            .glyphs()
            .iter()
            .zip(run.located())
            .zip(cosmic_run.glyphs.iter())
        {
            assert_eq!(glyph.x().to_bits(), cosmic.x.to_bits());
            if key.face_index() == bitmap {
                snapped += 1;
                // Its pen unsnapped: the drawing offset is the snap's.
                let (_, bin) = cosmic_text::SubpixelBin::new(glyph.x());
                off_pixel += usize::from(bin as u8 != 0);
                assert_eq!(
                    (key.x_bin(), x),
                    (0, glyph.x().round() as i32),
                    "{}",
                    glyph.x()
                );
            } else {
                let pen = cosmic.font_size.mul_add(cosmic.x_offset, cosmic.x);
                let (whole, bin) = cosmic_text::SubpixelBin::new(pen);
                assert_eq!((key.x_bin(), x), (bin as u32, whole), "{pen}");
                plain_bins.push(bin as u8);
            }
        }
    }
    assert_eq!(snapped, 2);
    assert!(
        off_pixel >= 1,
        "anchor: a bitmap glyph's pen off bin 0 before its snap"
    );
    plain_bins.sort_unstable();
    plain_bins.dedup();
    assert!(plain_bins.len() >= 2, "anchor: {plain_bins:?}");
}

/// Each glyph's kept place (F-966: worked out when the shape is made, so a
/// paint calls no cosmic-text per glyph) is the one its shape gives at its
/// run's baseline and tag after every change the engine makes at shape
/// time: the face named, the weight its face draws, a bitmap glyph's snap
/// to a whole pixel. Over letter-spaced lines that wrap, at a weight the
/// static faces do not draw, at two scales, and again with lines
/// `max_lines` hides (whose runs only this test reads).
#[test]
fn a_glyph_s_kept_place_is_its_shape_s_after_every_shape_time_change() {
    let library = plain_and_bitmap_library();
    let mut engine = TextEngine::new(&library);
    let mut fonts = library.font_system();
    let (table, tag) = library.face_table();
    let bitmap = face_of(&mut engine, "ɐ", &TextStyle::default());
    let style = TextStyle::default()
        .font_size(13.3)
        .letter_spacing(0.37)
        .bold();
    let (mut snapped, mut rewritten, mut glyphs, mut lines) = (0, 0, 0, 0);
    let mut hidden = 0;
    let wrapped = "aaɐa bbbɐ caɐa dɐdd eeɐ";
    let passes = [
        (wrapped, Some(60), 1.0, style),
        (wrapped, Some(60), 2.0, style),
        ("aaɐa\ndɐdd eeɐ", None, 1.0, style.max_lines(1)),
    ];
    for (text, width, scale, style) in passes {
        let shaped = engine.shape_style(text, &style, width, scale).clone();
        let mut scaled = style;
        scaled.font_size *= scale;
        scaled.shape.letter_spacing *= scale;
        let buffer = crate::TextBuffer::with_flags(
            &mut fonts,
            text,
            &scaled,
            width.map(|w| w as f32),
            hinting(scale, scaled.font_size),
        );
        hidden += shaped.glyph_runs().len() - shaped.displayed_runs().len();
        for (run, cosmic_run) in shaped
            .glyph_runs()
            .iter()
            .zip(buffer.buffer().layout_runs())
        {
            lines += 1;
            let count = crate::buffer_cache::cluster_count(cosmic_run.glyphs);
            let spacing = buffer.letter_spacing();
            for (kept, (cluster, cosmic)) in run
                .located()
                .zip(crate::buffer_cache::cluster_indices(cosmic_run.glyphs))
            {
                let visual = if cosmic_run.rtl {
                    count - 1 - cluster
                } else {
                    cluster
                };
                let mut expected = cosmic.clone();
                expected.x += spacing * visual as f32;
                let face_index = table.index_of(expected.font_id).expect("face in table");
                let font = fonts
                    .get_font(expected.font_id, expected.font_weight)
                    .expect("font opens");
                expected.font_weight =
                    DrawnWeight::of(font.as_swash(), expected.font_id, fonts.db())
                        .at(expected.font_weight);
                if face_index == bitmap {
                    let pen = expected.font_size.mul_add(expected.x_offset, expected.x);
                    expected.x_offset = (pen.round() - expected.x) / expected.font_size;
                }
                let phys = expected.physical((0.0, run.line_y()), 1.0);
                let expected_place = (
                    GlyphKey::of(tag, face_index, &phys.cache_key),
                    [phys.x, phys.y],
                );
                assert_eq!(
                    kept,
                    expected_place,
                    "at {scale}x on the run at {}",
                    run.line_y()
                );
                let (key, _) = kept;
                assert_ne!(key.library_tag(), 0, "a tag named");
                if face_index == bitmap {
                    assert_eq!(key.x_bin(), 0, "snapped bitmap glyph has x_bin 0");
                    snapped += 1;
                }
                rewritten += usize::from(key.weight() != 700);
                glyphs += 1;
            }
        }
    }
    assert!(lines >= 4, "anchor: the lines wrap ({lines} at two scales)");
    assert!(hidden >= 1, "anchor: a run max_lines hides is read");
    assert!(snapped >= 8, "anchor: {snapped} bitmap glyphs snapped");
    assert!(
        rewritten == glyphs,
        "anchor: {rewritten} of {glyphs} glyphs keyed at their static face's weight"
    );
}

/// Only the displayed lines mark a shape as having colour faces: a colour
/// bitmap glyph on a line `max_lines` hides leaves it on the plain
/// pipeline. On every platform (the Apple Color Emoji case is
/// macOS-only).
#[test]
fn a_hidden_line_s_colour_glyph_leaves_the_shape_plain_on_every_platform() {
    let library = plain_and_bitmap_library();
    let mut engine = TextEngine::new(&library);
    for (lines, colour) in [(1, false), (2, true)] {
        let shaped = engine
            .shape_style("ab\nɐ", &TextStyle::default().max_lines(lines), None, 1.0)
            .clone();
        assert_eq!(shaped.glyph_runs().len(), 2, "anchor: both lines shaped");
        assert_eq!(shaped.displayed_runs().len(), lines as usize);
        assert_eq!(shaped.has_color_faces(), colour, "{lines} lines");
    }
}

#[cfg(target_os = "macos")]
mod apple {
    use cosmic_text::SubpixelBin;

    use super::*;
    use crate::color_glyph::Record;

    /// Apple Color Emoji, open, with 😀's key at 13 px to build others
    /// from.
    struct Apple {
        library: FontLibrary,
        engine: TextEngine,
        font: RasterFont,
        grin: GlyphKey,
    }

    impl Apple {
        fn new() -> Self {
            let library = FontLibrary::builder()
                .system_fonts(crate::SystemFonts::Curated)
                .app_family("Apple Color Emoji")
                .build();
            let mut engine = TextEngine::new(&library);
            let shaped = engine
                .shape_style("😀", &Self::style(13.0), None, 1.0)
                .clone();
            assert!(shaped.has_color_faces());
            let (grin, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
            let font = engine.font_of(grin).expect("the face").clone();
            assert_eq!(ColorClass::of(&font.as_swash()), ColorClass::Bitmap);
            Self {
                library,
                engine,
                font,
                grin,
            }
        }

        fn style(size: f32) -> TextStyle {
            TextStyle::default()
                .font_family("Apple Color Emoji")
                .font_size(size)
        }

        /// Glyph `glyph` at `size` px, on a whole pixel.
        fn key(&self, glyph: u16, size: f32) -> GlyphKey {
            let mut key = self.grin.cache_key(self.font.0.id());
            key.glyph_id = glyph;
            key.font_size_bits = size.to_bits();
            key.x_bin = SubpixelBin::Zero;
            key.y_bin = SubpixelBin::Zero;
            GlyphKey::of(self.grin.library_tag(), self.grin.face_index(), &key)
        }

        fn sbix(&self) -> Sbix<'_> {
            Sbix::of(&self.font.as_swash()).expect("an sbix table")
        }

        /// The ppem of the strike `out` was drawn from.
        fn strike_of(&self, out: &RasterImage) -> u16 {
            let Some(index) = out.1 else {
                panic!("not a colour bitmap: {:?}", out.0.source);
            };
            self.sbix().strike(index as usize).expect("the strike").0
        }

        fn advance(&self, glyph: u16, size: f32) -> f32 {
            advance_of(&self.font.as_swash(), glyph, size)
        }
    }

    /// A declared Apple Color Emoji style prewarms its template glyphs at
    /// x bin 0 only, as shapes locate a bitmap face's glyphs on whole
    /// pixels; the other three bins would be rasters nothing asks for.
    #[test]
    fn a_bitmap_face_prewarms_bin_0_only() {
        let library = FontLibrary::builder()
            .system_fonts(crate::SystemFonts::Curated)
            .app_family("Apple Color Emoji")
            .build();
        let mut declared = crate::DeclaredStyles::new();
        declared.declare(&Apple::style(13.0));
        let (mut engine, _) = TextEngine::prepared(&library, &declared);
        let mut keys = Vec::new();
        engine.prewarm_glyphs(2.0, &mut keys);
        assert!(keys.len() >= 12, "the digits, # and *: {}", keys.len());
        assert!(keys.iter().all(|key| key.x_bin() == 0), "{keys:?}");
    }

    /// A glyph whose box would pass `MAX_SIDE` fails, counted, before
    /// anything is decoded, and has no ink box; one at the bound draws.
    #[test]
    fn a_box_past_the_largest_side_fails() {
        let apple = Apple::new();
        let glyph = apple.grin.glyph_id();
        let mut rasterizer = GlyphRasterizer::new();
        let mut out = RasterImage::new();
        let at_bound = apple.key(glyph, 1_024.0);
        assert_eq!(
            rasterizer.rasterize_key(&apple.font, at_bound, &mut out),
            Ok(true)
        );
        assert_eq!(out.size(), [1_024, 1_024]);
        assert!(rasterizer.ink_box(&apple.font, at_bound).is_some());
        let past = apple.key(glyph, 1_025.0);
        assert_eq!(
            rasterizer.rasterize_key(&apple.font, past, &mut out),
            Err(ColorFailed)
        );
        assert_eq!(rasterizer.ink_box(&apple.font, past), None);
    }

    /// The strike is the smallest at or above the drawn side, round(k ×
    /// size), that holds the glyph: 26.5 px picks 32, never 26; past 160
    /// the largest; with k = 1.25, 26 px (13 pt at 2x) draws a 33 px image
    /// from the 40 strike, not the 26.
    #[test]
    fn the_strike_follows_the_drawn_side() {
        let apple = Apple::new();
        let glyph = apple.grin.glyph_id();
        let mut rasterizer = GlyphRasterizer::new();
        let mut out = RasterImage::new();
        for (size, ppem) in [
            (13.0, 20),
            (20.0, 20),
            (26.0, 26),
            (26.4, 26),
            (26.5, 32),
            (40.0, 40),
            (161.0, 160),
            (200.0, 160),
        ] {
            let key = apple.key(glyph, size);
            assert_eq!(
                rasterizer.rasterize_key(&apple.font, key, &mut out),
                Ok(true)
            );
            assert_eq!(apple.strike_of(&out), ppem, "{size} px");
        }
        rasterizer.set_apple_side_em(1.25);
        let key = apple.key(glyph, 26.0);
        assert_eq!(
            rasterizer.rasterize_key(&apple.font, key, &mut out),
            Ok(true)
        );
        assert_eq!((apple.strike_of(&out), out.size()), (40, [33, 33]));
    }

    /// A glyph the strike just at or above the side lacks is drawn from
    /// the next one that holds it.
    #[test]
    fn the_strike_holds_the_glyph() {
        let apple = Apple::new();
        let sbix = apple.sbix();
        let strikes: Vec<(u16, usize)> = (0..sbix.strike_count())
            .map(|index| sbix.strike(index).expect("a strike"))
            .collect();
        let mut by_ppem = strikes.clone();
        by_ppem.sort_unstable();
        let mut rasterizer = GlyphRasterizer::new();
        let mut out = RasterImage::new();
        let mut cases = 0;
        'glyphs: for glyph in 0..sbix.glyph_count() {
            for (ppem, offset) in &by_ppem {
                let held = |offset: usize| sbix.record(offset, glyph).is_some();
                if held(*offset) || !strikes.iter().any(|&(_, other)| held(other)) {
                    continue;
                }
                let key = apple.key(glyph, f32::from(*ppem));
                assert_eq!(
                    rasterizer.rasterize_key(&apple.font, key, &mut out),
                    Ok(true),
                    "glyph {glyph} at {ppem} px"
                );
                let drawn = apple.strike_of(&out);
                let offset = strikes.iter().find(|(p, _)| *p == drawn).unwrap().1;
                assert!(held(offset), "glyph {glyph} at {ppem} px from {drawn}");
                cases += 1;
                if cases == 40 {
                    break 'glyphs;
                }
            }
        }
        assert!(cases > 0, "anchor: some strike lacks a glyph another holds");
    }

    /// Every edge rounded, centre-anchored: a round(size) square, centred
    /// half the advance after the pen and 0.375 em above the baseline, so
    /// its bottom sits 0.125 em below (swash's 100-unit drop); the PNG is
    /// its strike's own size; the ink box is the raster's box.
    #[test]
    fn apple_s_box_is_centred_and_rounded() {
        let apple = Apple::new();
        let glyph = apple.grin.glyph_id();
        let sbix = apple.sbix();
        for index in 0..sbix.strike_count() {
            let (ppem, offset) = sbix.strike(index).unwrap();
            let Ok(Some(record)) = sbix.resolve(offset, glyph) else {
                panic!("😀 in every strike");
            };
            assert_eq!(
                record.size,
                [u32::from(ppem); 2],
                "the PNG is its strike's size"
            );
        }
        let mut rasterizer = GlyphRasterizer::new();
        let mut out = RasterImage::new();
        for quarter in 32..=192 {
            let size = quarter as f32 / 4.0;
            let key = apple.key(glyph, size);
            assert_eq!(
                rasterizer.rasterize_key(&apple.font, key, &mut out),
                Ok(true)
            );
            let edge = size.round();
            let left = (apple.advance(glyph, size) / 2.0 - edge / 2.0).round();
            let top = (-0.375 * size - edge / 2.0).round();
            let want = [left, top, left + edge, top + edge].map(|v| v as i32);
            assert_eq!(box_of(out.0.placement), Some(want), "{size} px");
            assert_eq!(
                rasterizer.ink_box(&apple.font, key),
                Some(want),
                "{size} px"
            );
            assert!(
                want[3] >= 1,
                "{size} px: the bottom dips below the baseline"
            );
        }
    }

    /// The source side of the RGBA texel contract, byte for byte: at a
    /// strike's own size the raster is swash's decode of the PNG, straight
    /// alpha and sRGB-encoded, R G B A.
    #[test]
    fn at_a_strike_s_size_the_raster_is_the_png() {
        let apple = Apple::new();
        let glyph = apple.grin.glyph_id();
        let mut rasterizer = GlyphRasterizer::new();
        let mut out = RasterImage::new();
        let key = apple.key(glyph, 26.0);
        assert_eq!(
            rasterizer.rasterize_key(&apple.font, key, &mut out),
            Ok(true)
        );
        let index = (0..apple.sbix().strike_count())
            .find(|&index| apple.sbix().strike(index).unwrap().0 == 26)
            .unwrap();
        let mut context = ScaleContext::new();
        let mut scaler = context.builder(apple.font.as_swash()).size(26.0).build();
        let mut png = SwashImage::new();
        assert!(scaler.scale_color_bitmap_into(glyph, StrikeWith::Index(index as u32), &mut png));
        assert_eq!(out.size(), [png.placement.width, png.placement.height]);
        assert!(out.0.data == png.data, "the decode, untouched");
        assert!(
            out.0.data.chunks_exact(4).any(|t| t[3] > 0 && t[3] < 255),
            "anchor: edges"
        );
        // Straight alpha on its own terms: some edge texel has a colour
        // byte above its alpha, which a premultiplied texel cannot.
        assert!(
            out.0
                .data
                .chunks_exact(4)
                .any(|t| t[3] < 255 && t[..3].iter().any(|&c| c > t[3])),
            "straight, not premultiplied"
        );
    }

    /// Every `png ` record of every Apple Color Emoji strike decodes, by
    /// KUI's decoder, to the bytes swash's decoder gives it (31,707 PNGs on
    /// macOS 27: RGBA, grey with alpha and a palette). Re-run on any `png`
    /// bump in Cargo.lock (F-772).
    #[test]
    #[ignore = "every PNG: run on a png bump"]
    fn every_apple_png_decodes_as_swash_decodes_it() {
        let apple = Apple::new();
        let swash = apple.font.as_swash();
        let sbix = apple.sbix();
        let mut context = ScaleContext::new();
        let mut theirs = SwashImage::new();
        let mut ours = Vec::new();
        let mut pngs = 0;
        for index in 0..sbix.strike_count() {
            let (ppem, offset) = sbix.strike(index).unwrap();
            let mut scaler = context
                .builder(swash)
                .size(f32::from(ppem))
                .hint(false)
                .build();
            for glyph in 0..sbix.glyph_count() {
                let Some((_, Record::Png { size, body })) = sbix.record(offset, glyph) else {
                    continue;
                };
                let bytes = sbix.png(&crate::color_glyph::Resolved {
                    image_glyph: glyph,
                    flip: false,
                    size,
                    origin: [0, 0],
                    png: body,
                });
                let decoded = bytes.and_then(|bytes| crate::color_png::decode(bytes, &mut ours));
                assert_eq!(decoded, Some(size), "strike {ppem}, glyph {glyph}");
                assert!(scaler.scale_color_bitmap_into(
                    glyph,
                    StrikeWith::Index(index as u32),
                    &mut theirs
                ));
                assert_eq!(size, [theirs.placement.width, theirs.placement.height]);
                assert!(ours == theirs.data, "strike {ppem}, glyph {glyph}");
                pngs += 1;
            }
        }
        assert!(pngs > 30_000, "anchor: {pngs} PNGs");
        eprintln!("{pngs} PNGs decode as swash decodes them");
    }

    /// 😀 four times at 13.3 px: pens in three subpixel bins, one key, each
    /// on the nearest whole pixel.
    #[test]
    fn an_emoji_is_one_key_at_any_x() {
        let mut apple = Apple::new();
        let shaped = apple
            .engine
            .shape_style("😀😀😀😀", &Apple::style(13.3), None, 1.0)
            .clone();
        let run = &shaped.glyph_runs()[0];
        let pens: Vec<f32> = run.glyphs().iter().map(|glyph| glyph.x()).collect();
        let mut bins: Vec<_> = pens
            .iter()
            .map(|&pen| SubpixelBin::new(pen).1 as u8)
            .collect();
        bins.sort_unstable();
        bins.dedup();
        assert!(bins.len() >= 3, "anchor: pens {pens:?}");
        let located: Vec<_> = run.located().collect();
        assert_eq!(located.len(), 4);
        for ((key, [x, _]), pen) in located.iter().zip(&pens) {
            assert_eq!(*key, located[0].0, "one key");
            assert_eq!(key.x_bin(), 0);
            assert_eq!(*x, pen.round() as i32, "{pen}");
        }
    }

    /// In a line that mixes faces only the bitmap face's glyphs go on
    /// whole pixels: the text around the emoji keeps its subpixel bins.
    #[test]
    fn only_the_bitmap_face_s_glyphs_are_snapped() {
        let mut apple = Apple::new();
        let style = TextStyle::default().font_size(13.3);
        let shaped = apple
            .engine
            .shape_style("aaaa😀aaaa😀aaaa", &style, None, 1.0)
            .clone();
        let mut fonts = apple.library.font_system();
        let buffer = crate::TextBuffer::with_flags(
            &mut fonts,
            "aaaa😀aaaa😀aaaa",
            &style,
            None,
            hinting(1.0, style.font_size),
        );
        let (mut emoji, mut plain_bins) = (0, Vec::new());
        for (run, cosmic_run) in shaped
            .glyph_runs()
            .iter()
            .zip(buffer.buffer().layout_runs())
        {
            for ((glyph, (key, [x, _])), cosmic) in run
                .glyphs()
                .iter()
                .zip(run.located())
                .zip(cosmic_run.glyphs.iter())
            {
                let pen = cosmic.font_size.mul_add(cosmic.x_offset, cosmic.x);
                if key.face_index() == apple.grin.face_index() {
                    emoji += 1;
                    assert_eq!((key.x_bin(), x), (0, glyph.x().round() as i32));
                } else {
                    let (whole, bin) = SubpixelBin::new(pen);
                    assert_eq!((key.x_bin(), x), (bin as u32, whole), "{pen}");
                    plain_bins.push(bin as u8);
                }
            }
        }
        assert_eq!(emoji, 2);
        plain_bins.sort_unstable();
        plain_bins.dedup();
        assert!(plain_bins.len() >= 2, "anchor: {plain_bins:?}");
    }

    /// Only the displayed lines mark a shape as having colour faces: an
    /// emoji on a line `max_lines` hides leaves it on the plain pipeline.
    #[test]
    fn a_hidden_line_s_emoji_leaves_the_shape_plain() {
        let mut apple = Apple::new();
        for (lines, colour) in [(1, false), (2, true)] {
            let shaped = apple
                .engine
                .shape_style("ab\n😀", &TextStyle::default().max_lines(lines), None, 1.0)
                .clone();
            assert_eq!(shaped.glyph_runs().len(), 2, "anchor: both lines shaped");
            assert_eq!(shaped.displayed_runs().len(), lines as usize);
            assert_eq!(shaped.has_color_faces(), colour, "{lines} lines");
        }
    }

    /// A `flip` glyph draws its named glyph mirrored, pixel for pixel: at
    /// a strike's size (copied), down from one and up from one.
    #[test]
    fn a_flip_glyph_is_its_named_glyph_mirrored() {
        let apple = Apple::new();
        let sbix = apple.sbix();
        let (_, offset) = (0..sbix.strike_count())
            .map(|index| sbix.strike(index).unwrap())
            .find(|(ppem, _)| *ppem == 26)
            .unwrap();
        let (flipped, named) = (0..sbix.glyph_count())
            .find_map(|glyph| match sbix.record(offset, glyph) {
                Some((_, Record::Flip(named))) => Some((glyph, named)),
                _ => None,
            })
            .expect("anchor: a flip record");
        let mut rasterizer = GlyphRasterizer::new();
        let (mut a, mut b) = (RasterImage::new(), RasterImage::new());
        for size in [26.0, 17.0, 161.5] {
            assert_eq!(
                rasterizer.rasterize_key(&apple.font, apple.key(flipped, size), &mut a),
                Ok(true)
            );
            assert_eq!(
                rasterizer.rasterize_key(&apple.font, apple.key(named, size), &mut b),
                Ok(true)
            );
            assert_eq!(a.size(), b.size(), "{size} px");
            let width = a.size()[0] as usize * 4;
            let mirrored: Vec<u8> =
                b.0.data
                    .chunks_exact(width)
                    .flat_map(|row| row.chunks_exact(4).rev().flatten().copied())
                    .collect();
            assert!(
                a.0.data == mirrored,
                "glyph {flipped} mirrors {named} at {size} px"
            );
            assert!(a.0.data != b.0.data, "anchor: not symmetric");
        }
    }

    /// harfrust's AAT `morx` forms ZWJ sequences, skin tones and flags into
    /// one glyph each (Advanced shaping; Basic maps code points one to
    /// one).
    #[test]
    fn sequences_shape_to_one_glyph() {
        let mut apple = Apple::new();
        for text in ["👨\u{200d}👩\u{200d}👧", "👍🏽", "🇺🇸"] {
            let shaped = apple
                .engine
                .shape_style(text, &Apple::style(13.0), None, 1.0)
                .clone();
            let glyphs: usize = shaped
                .glyph_runs()
                .iter()
                .map(|run| run.glyphs().len())
                .sum();
            assert_eq!(glyphs, 1, "{text}");
        }
    }

    /// Every glyph some strike holds draws at 13 and 26 px: no blank, no
    /// colour failure (`flip` records included), some ink, and the ink box
    /// is the raster's box.
    #[test]
    fn every_apple_glyph_draws_at_13_and_26_px() {
        let apple = Apple::new();
        let sbix = apple.sbix();
        let strikes: Vec<usize> = (0..sbix.strike_count())
            .map(|index| sbix.strike(index).unwrap().1)
            .collect();
        let mut rasterizer = GlyphRasterizer::new();
        let mut out = RasterImage::new();
        let (mut drawn, mut flips) = (0, 0);
        let (mut blank, mut failed, mut clear, mut boxes) = (vec![], vec![], vec![], vec![]);
        for glyph in 0..sbix.glyph_count() {
            if !strikes
                .iter()
                .any(|&offset| sbix.record(offset, glyph).is_some())
            {
                continue;
            }
            flips += usize::from(matches!(
                sbix.record(strikes[0], glyph),
                Some((_, Record::Flip(_)))
            ));
            for size in [13.0, 26.0] {
                let key = apple.key(glyph, size);
                match rasterizer.rasterize_key(&apple.font, key, &mut out) {
                    Ok(true) => {
                        drawn += 1;
                        if !out.0.data.chunks_exact(4).any(|texel| texel[3] > 0) {
                            clear.push((glyph, size));
                        }
                        if rasterizer.ink_box(&apple.font, key) != box_of(out.0.placement) {
                            boxes.push((glyph, size));
                        }
                    }
                    Ok(false) => blank.push((glyph, size)),
                    Err(ColorFailed) => failed.push((glyph, size)),
                }
            }
        }
        assert!(blank.is_empty(), "blanks: {blank:?}");
        assert!(failed.is_empty(), "colour failures: {failed:?}");
        assert!(clear.is_empty(), "drawn without ink: {clear:?}");
        assert!(
            boxes.is_empty(),
            "ink box other than the raster's: {boxes:?}"
        );
        assert!(drawn > 6_000, "anchor: {drawn} rasters");
        assert!(flips > 100, "anchor: {flips} flip records");
    }

    /// Every Apple Color Emoji raster, hashed: every glyph some strike
    /// holds at 13 and 26 px, and every eighth one at each strike's own
    /// size, through `rasterize_key` (answer, placement and texels). The
    /// sum was recorded by this test at add4f26a6 (on 87846fe89, when swash
    /// still decoded every PNG), with `cargo test -p kui-text --lib --
    /// every_apple_raster_hashes_as_recorded`, whose failure names the sum
    /// it found; so the decoder KUI uses now must give the same bytes
    /// (F-772). Changed one texel, the sum changes. The sum is of one
    /// version of the font, named by its `sbix` length and `head` checksum:
    /// another version fails the test, naming it, unless
    /// `KUI_SKIP_APPLE_HASH` is set, when it skips it, saying so. After a
    /// macOS font update the ignored all-PNG test above is the oracle:
    /// once it passes, re-record `FONT` and the sum.
    #[test]
    fn every_apple_raster_hashes_as_recorded() {
        const RECORDED: u64 = 0x11ac_019a_0ae5_2012;
        const FONT: (usize, u32) = (191_134_508, 0x3efc_8fd7);
        let apple = Apple::new();
        let swash = apple.font.as_swash();
        let font = (
            swash
                .table(swash::tag_from_bytes(b"sbix"))
                .map_or(0, <[u8]>::len),
            swash
                .table(swash::tag_from_bytes(b"head"))
                .and_then(|head| head.get(8..12))
                .map_or(0, |bytes| u32::from_be_bytes(bytes.try_into().unwrap())),
        );
        if font != FONT {
            assert!(
                std::env::var_os("KUI_SKIP_APPLE_HASH").is_some(),
                "Apple Color Emoji is not the font the sum was recorded on: {font:?}. Once \
                 the ignored all-PNG test passes on it, set FONT to that and RECORDED to the \
                 sum this test then names; or set KUI_SKIP_APPLE_HASH=1 to skip it"
            );
            eprintln!(
                "skipped: Apple Color Emoji is not the font the sum was recorded on: {font:?}"
            );
            return;
        }
        let sbix = apple.sbix();
        let strikes: Vec<(u16, usize)> = (0..sbix.strike_count())
            .map(|index| sbix.strike(index).unwrap())
            .collect();
        let mut rasterizer = GlyphRasterizer::new();
        let mut out = RasterImage::new();
        let mut hash = Fnv::default();
        let mut rasters = 0;
        for glyph in 0..sbix.glyph_count() {
            if !strikes
                .iter()
                .any(|&(_, offset)| sbix.record(offset, glyph).is_some())
            {
                continue;
            }
            let own = strikes.iter().map(|&(ppem, _)| f32::from(ppem));
            let sizes: Vec<f32> = if glyph % 8 == 0 {
                [13.0, 26.0].into_iter().chain(own).collect()
            } else {
                vec![13.0, 26.0]
            };
            for size in sizes {
                let drawn = rasterizer.rasterize_key(&apple.font, apple.key(glyph, size), &mut out);
                let placement = out.0.placement;
                hash.write(&glyph.to_le_bytes());
                hash.write(&size.to_bits().to_le_bytes());
                hash.write(&[u8::from(drawn == Ok(true)), u8::from(drawn.is_err())]);
                for value in [placement.left, placement.top] {
                    hash.write(&value.to_le_bytes());
                }
                for value in [placement.width, placement.height] {
                    hash.write(&value.to_le_bytes());
                }
                hash.write(&out.0.data);
                rasters += 1;
            }
        }
        assert!(rasters > 9_000, "anchor: {rasters} rasters");
        assert_eq!(hash.0, RECORDED, "{rasters} rasters hash {:#018x}", hash.0);
    }

    /// FNV-1a, 64 bits: a sum that is the same on every run and toolchain.
    struct Fnv(u64);

    impl Default for Fnv {
        fn default() -> Self {
            Self(0xcbf2_9ce4_8422_2325)
        }
    }

    impl Fnv {
        fn write(&mut self, bytes: &[u8]) {
            for &byte in bytes {
                self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
    }

    /// What a colour raster costs, warm: 😀-range glyphs decoded and
    /// resampled at 13 and 26 px, and copied at a strike's size. Timed,
    /// so ignored by default; run in release:
    /// `cargo test --release -p kui-text --lib what_a_colour_raster_costs -- --ignored --nocapture`.
    #[test]
    #[ignore = "timed"]
    fn what_a_colour_raster_costs() {
        use std::time::Instant;
        let apple = Apple::new();
        let first = apple.grin.glyph_id();
        let glyphs: Vec<u16> = (first..first.saturating_add(200)).collect();
        for size in [13.0, 20.0, 26.0, 40.0, 52.0] {
            let keys: Vec<_> = glyphs.iter().map(|&glyph| apple.key(glyph, size)).collect();
            let mut rasterizer = GlyphRasterizer::new();
            let mut out = RasterImage::new();
            let mut runs: Vec<f64> = (0..9)
                .map(|_| {
                    let start = Instant::now();
                    for &key in &keys {
                        let _ = std::hint::black_box(rasterizer.rasterize_key(
                            &apple.font,
                            key,
                            &mut out,
                        ));
                    }
                    start.elapsed().as_nanos() as f64 / keys.len() as f64
                })
                .collect();
            runs.sort_by(f64::total_cmp);
            eprintln!("colour raster at {size} px: {:.0} ns a glyph", runs[4]);
        }
    }
}
