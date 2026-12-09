//! The colour glyph path: colour outlines come out straight
//! alpha, an sbix record KUI cannot draw fails counted, and on macOS every
//! Apple Color Emoji glyph draws from the strike, record and box KUI picks.

use swash::FontRef;
use swash::scale::StrikeWith;
use swash::scale::image::Content;

use super::*;
use crate::library::tests::{TUFFY, bundled};
use crate::{FontLibrary, TextEngine, TextStyle};

/// An OpenType file of `tables`, sorted by tag as readers search them.
fn font_file(tables: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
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
fn tables_of(data: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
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

/// Only swash's colour outline composite is premultiplied: a colour
/// bitmap it decoded (from a face with both) is handed on as it came.
#[test]
fn only_a_colour_outline_is_un_premultiplied() {
    let premultiplied = vec![100, 50, 25, 128];
    let mut image = SwashImage::new();
    image.content = Content::Color;
    image.data.clone_from(&premultiplied);
    image.source = Source::ColorBitmap(StrikeWith::BestFit);
    straighten(&mut image);
    assert_eq!(image.data, premultiplied, "a decoded bitmap is straight");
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
    maxp.extend_from_slice(&4_u16.to_be_bytes());
    let file = font_file(&[
        (*b"maxp", maxp),
        (*b"sbix", crate::color_glyph::tests::table()),
    ]);
    let swash = FontRef::from_index(&file, 0).expect("the file reads");
    assert_eq!(ColorClass::of(&swash), ColorClass::Bitmap);
    let face = BitmapFace {
        id: fontdb::ID::dummy(),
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
    let record = found.record.expect("an sbix record");
    assert_eq!((record.image_glyph, record.flip), (1, true));
    let Some(Ok(png)) = bitmaps.find(face, &swash, 1, 20.0) else {
        panic!("a PNG is found");
    };
    assert_eq!(png.record.map(|record| record.origin), Some([300, -4]));
}

#[cfg(target_os = "macos")]
mod apple {
    use cosmic_text::SubpixelBin;

    use super::*;
    use crate::color_glyph::Record;

    /// Apple Color Emoji, open, with 😀's key at 13 px to build others
    /// from.
    struct Apple {
        _library: FontLibrary,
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
                _library: library,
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
            let swash::scale::Source::ColorBitmap(StrikeWith::Index(index)) = out.0.source else {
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
        let pens: Vec<f32> = run.glyphs().iter().map(|glyph| glyph.layout().x).collect();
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
        let shaped = apple
            .engine
            .shape_style(
                "aaaa😀aaaa😀aaaa",
                &TextStyle::default().font_size(13.3),
                None,
                1.0,
            )
            .clone();
        let (mut emoji, mut plain_bins) = (0, Vec::new());
        for run in shaped.glyph_runs() {
            for (glyph, (key, [x, _])) in run.glyphs().iter().zip(run.located()) {
                let layout = glyph.layout();
                let pen = layout.font_size.mul_add(layout.x_offset, layout.x);
                if key.face_index() == apple.grin.face_index() {
                    emoji += 1;
                    assert_eq!((key.x_bin(), x), (0, layout.x.round() as i32));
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
