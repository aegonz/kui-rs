//! Glyph rasterization from handed-over font handles, with no engine.
//!
//! A [`TextEngine`](crate::TextEngine) hands its resolved faces out as a
//! [`RasterFonts`] snapshot; a raster thread keeps a [`GlyphRasterizer`] of
//! its own and rasterizes any glyph key against them, with no
//! `FontSystem` and no lock.

use std::sync::Arc;

use cosmic_text::{CacheKey, CacheKeyFlags, SwashImage};
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Angle, Format, Transform, Vector};

use crate::GlyphKey;

/// A face as glyph keys name it: a face of the font library at the weight
/// a variable face is instanced at. Equal in every engine built from one
/// [`FontLibrary`](crate::FontLibrary).
///
/// Its fields are private: compare, hash and order it, and look its face
/// up in [`RasterFonts`].
///
/// ```
/// fn same_face(a: kui_text::GlyphKey, b: kui_text::GlyphKey) -> bool {
///     let face: kui_text::FaceKey = a.face();
///     face == b.face()
/// }
/// ```
///
/// ```compile_fail,E0616
/// fn weight(face: kui_text::FaceKey) -> u16 {
///     face.weight.0
/// }
/// ```
///
/// Nor is one made from a cosmic-text key outside the crate:
///
/// ```compile_fail,E0624
/// let _ = kui_text::FaceKey::of;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FaceKey {
    /// The face's font-database id.
    pub(crate) id: fontdb::ID,
    /// The weight a variable face is instanced at.
    pub(crate) weight: fontdb::Weight,
}

impl FaceKey {
    /// The face a glyph cache key names.
    #[must_use]
    pub(crate) const fn of(key: &CacheKey) -> Self {
        Self {
            id: key.font_id,
            weight: key.font_weight,
        }
    }
}

/// A loaded face a raster thread can rasterize from: cheap to clone,
/// `Send + Sync`.
#[derive(Clone, Debug)]
pub struct RasterFont(pub(crate) Arc<cosmic_text::Font>);

impl RasterFont {
    /// The face as swash reads it.
    #[must_use]
    pub fn as_swash(&self) -> swash::FontRef<'_> {
        self.0.as_swash()
    }
}

/// The faces an engine has resolved, sorted by [`FaceKey`]: a snapshot the
/// engine republishes only when it resolves a new face.
#[derive(Clone, Debug, Default)]
pub struct RasterFonts(pub(crate) Arc<[(FaceKey, RasterFont)]>);

impl RasterFonts {
    /// The face `face`, if the engine had resolved it.
    #[must_use]
    pub fn get(&self, face: FaceKey) -> Option<&RasterFont> {
        self.0
            .binary_search_by_key(&face, |(key, _)| *key)
            .ok()
            .map(|index| &self.0[index].1)
    }

    /// The face a glyph cache key names.
    #[must_use]
    pub fn for_glyph(&self, key: &CacheKey) -> Option<&RasterFont> {
        self.get(FaceKey::of(key))
    }

    /// The face a [`GlyphKey`] names.
    #[must_use]
    pub fn for_key(&self, key: GlyphKey) -> Option<&RasterFont> {
        self.get(key.face())
    }

    /// The faces held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no face is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `self` and `other` are one snapshot.
    #[must_use]
    pub fn same_snapshot(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// A rasterized glyph: swash's image, reused across calls so a warm
/// rasterizer allocates nothing for its pixels.
pub type RasterImage = SwashImage;

/// Rasterizes glyphs with no `FontSystem`: one per raster thread.
#[derive(Default)]
pub struct GlyphRasterizer {
    context: ScaleContext,
}

impl GlyphRasterizer {
    /// A rasterizer with empty scaling caches.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Rasterize the glyph `key` names from `font` into `out`, as
    /// cosmic-text's `SwashCache::get_image_uncached` does (its
    /// `swash_image`, over a handed-over face). Returns `false`, leaving
    /// `out` cleared, when the glyph has no image (a space).
    ///
    /// `font` must be the face `key` names ([`RasterFonts::for_glyph`]).
    pub fn rasterize(&mut self, font: &RasterFont, key: CacheKey, out: &mut RasterImage) -> bool {
        debug_assert_eq!(font.0.id(), key.font_id, "the face the key names");
        let face = font.as_swash();
        let weight_axis = face
            .variations()
            .find_by_tag(swash::Tag::from_be_bytes(*b"wght"));
        let mut builder = self
            .context
            .builder(face)
            .size(f32::from_bits(key.font_size_bits))
            .hint(!key.flags.contains(CacheKeyFlags::DISABLE_HINTING));
        if let Some(axis) = weight_axis {
            builder = builder.normalized_coords(face.variations().normalized_coords([(
                swash::Tag::from_be_bytes(*b"wght"),
                f32::from(key.font_weight.0).clamp(axis.min_value(), axis.max_value()),
            )]));
        }
        let mut scaler = builder.build();
        let offset = if key.flags.contains(CacheKeyFlags::PIXEL_FONT) {
            Vector::new(key.x_bin.as_float().round(), key.y_bin.as_float().round())
        } else {
            Vector::new(key.x_bin.as_float(), key.y_bin.as_float())
        };
        // `render_into` resizes the pixels without zeroing what an earlier
        // glyph left; a fresh image (`get_image_uncached`) starts at zero.
        out.clear();
        Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ])
        .format(Format::Alpha)
        .offset(offset)
        .transform(
            key.flags
                .contains(CacheKeyFlags::FAKE_ITALIC)
                .then(|| Transform::skew(Angle::from_degrees(14.0), Angle::from_degrees(0.0))),
        )
        .render_into(&mut scaler, key.glyph_id, out)
    }

    /// Rasterize the glyph `key` names from `font` into `out`: the same
    /// pixels and placement as [`Self::rasterize`] of the cache key it
    /// wraps. The placement is from the glyph's whole-pixel position
    /// `(x, y)` ([`crate::GlyphRun::located`], y at the baseline):
    /// the image's left edge is at `x + placement.left` and its top edge
    /// at `y - placement.top`, y down.
    ///
    /// `font` must be the face `key` names ([`RasterFonts::for_key`]).
    pub fn rasterize_key(
        &mut self,
        font: &RasterFont,
        key: GlyphKey,
        out: &mut RasterImage,
    ) -> bool {
        self.rasterize(font, key.cache_key(), out)
    }
}

#[cfg(test)]
mod tests {
    use cosmic_text::{FontSystem, SwashCache};

    use super::*;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled};
    use crate::{FontLibrary, TextEngine, TextOverflow, TextStyle};

    /// Tuffy (the default, with no italic face), IBM Plex Sans and its
    /// italic.
    fn three_faces() -> FontLibrary {
        bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .default_family("Tuffy")
            .build()
    }

    #[test]
    fn handles_are_send_and_sync() {
        fn send_sync<T: Send + Sync>() {}
        fn send<T: Send>() {}
        send_sync::<RasterFont>();
        send_sync::<RasterFonts>();
        send::<GlyphRasterizer>();
    }

    /// Glyph cache keys from real shapes: three faces, sizes from 9 to 31
    /// px, every subpixel bin, synthesized italic (Tuffy has no italic
    /// face) and unhinted glyphs.
    fn cache_keys(engine: &mut TextEngine, wanted: usize) -> Vec<CacheKey> {
        let text = "AAPL 123.45 Wg@&%";
        let mut keys = Vec::new();
        for size in 9..32 {
            let base = TextStyle::default().font_size(size as f32);
            for style in [
                base,
                base.italic(),
                base.font_family("IBM Plex Sans"),
                base.font_family("IBM Plex Sans").italic(),
            ] {
                let shaped = engine.shape_style(text, &style, None, 1.0);
                for run in shaped.glyph_runs() {
                    for (index, glyph) in run.glyphs().iter().enumerate() {
                        let x = index as f32 * 0.3;
                        let mut key = glyph.physical((x, run.line_y())).cache_key;
                        if index % 5 == 0 {
                            key.flags |= CacheKeyFlags::DISABLE_HINTING;
                        }
                        if !keys.contains(&key) {
                            keys.push(key);
                        }
                    }
                }
                if keys.len() >= wanted {
                    keys.truncate(wanted);
                    return keys;
                }
            }
        }
        keys
    }

    #[test]
    fn the_rasterizer_matches_cosmic() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let keys = cache_keys(&mut engine, 200);
        assert_eq!(keys.len(), 200);
        assert!(
            keys.iter()
                .any(|key| key.flags.contains(CacheKeyFlags::FAKE_ITALIC)),
            "anchor: some keys synthesize italic"
        );
        let faces: Vec<_> = keys.iter().map(FaceKey::of).collect();
        assert!(
            faces.iter().any(|face| *face != faces[0]),
            "anchor: more than one face"
        );

        let fonts = engine.raster_fonts();
        let mut reference_system = FontSystem::new_with_locale_and_db("en-US".into(), library.db);
        let mut reference = SwashCache::new();
        let mut rasterizer = GlyphRasterizer::new();
        // One image for every key, so a byte an earlier glyph left behind
        // would show.
        let mut out = RasterImage::new();
        let mut drawn = 0;
        for key in keys {
            let font = fonts.for_glyph(&key).expect("the engine resolved the face");
            let ours = rasterizer.rasterize(font, key, &mut out);
            let theirs = reference.get_image_uncached(&mut reference_system, key);
            assert_eq!(ours, theirs.is_some(), "{key:?}");
            let Some(theirs) = theirs else {
                continue;
            };
            drawn += 1;
            assert_eq!(out.content, theirs.content, "{key:?}");
            let (a, b) = (out.placement, theirs.placement);
            assert_eq!(
                (a.left, a.top, a.width, a.height),
                (b.left, b.top, b.width, b.height),
                "{key:?}"
            );
            assert!(out.data == theirs.data, "{key:?}: pixels differ");
        }
        assert!(drawn > 150, "anchor: most keys draw ({drawn})");
    }

    #[test]
    fn a_glyph_key_wraps_its_cache_key() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let keys = cache_keys(&mut engine, 200);
        assert_eq!(keys.len(), 200);
        let mut wrapped: Vec<GlyphKey> = Vec::new();
        for key in &keys {
            let glyph = GlyphKey::new(*key);
            assert_eq!(glyph.cache_key(), *key);
            assert_eq!(glyph.face(), FaceKey::of(key));
            assert_eq!(glyph.glyph_id(), key.glyph_id);
            assert_eq!(glyph.font_size().to_bits(), key.font_size_bits);
            assert!(!wrapped.contains(&glyph), "distinct keys stay distinct");
            wrapped.push(glyph);
        }
    }

    #[test]
    fn rasterize_key_draws_what_rasterize_draws() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let keys = cache_keys(&mut engine, 200);
        let fonts = engine.raster_fonts();
        let (mut ours, mut theirs) = (GlyphRasterizer::new(), GlyphRasterizer::new());
        let (mut a, mut b) = (RasterImage::new(), RasterImage::new());
        let mut drawn = 0;
        for key in keys {
            let glyph = GlyphKey::new(key);
            let font = fonts.for_key(glyph).expect("the engine resolved the face");
            assert_eq!(
                font.as_swash().data.as_ptr(),
                fonts.for_glyph(&key).unwrap().as_swash().data.as_ptr()
            );
            let drew = ours.rasterize_key(font, glyph, &mut a);
            assert_eq!(drew, theirs.rasterize(font, key, &mut b), "{key:?}");
            drawn += usize::from(drew);
            let (p, q) = (a.placement, b.placement);
            assert_eq!(
                (p.left, p.top, p.width, p.height, a.content),
                (q.left, q.top, q.width, q.height, b.content),
                "{key:?}"
            );
            assert!(a.data == b.data, "{key:?}: pixels differ");
        }
        assert!(drawn > 150, "anchor: most keys draw ({drawn})");
    }

    #[test]
    fn locate_is_the_line_origin_position_of_the_shape_alone() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let (mut glyphs, mut binned, mut flipped, mut above) = (0, 0, 0, 0);
        for scale in [1.0, 1.5, 2.0] {
            for size in [9.0, 13.0, 17.5, 24.0] {
                let base = TextStyle::default().font_size(size);
                for style in [
                    base,
                    base.italic(),
                    base.font_family("IBM Plex Sans").letter_spacing(0.27),
                    base.font_family("IBM Plex Sans").italic(),
                ] {
                    let shaped = engine
                        .shape_style("AAPL 123.45 Wg@&% one two", &style, Some(90.0), scale)
                        .clone();
                    for run in shaped.glyph_runs() {
                        for glyph in run.glyphs() {
                            let (key, [x, y]) = glyph.locate(run.line_y());
                            let at = glyph.physical((0.0, run.line_y()));
                            assert_eq!((key, [x, y]), (GlyphKey::new(at.cache_key), [at.x, at.y]));
                            let bin = key.cache_key().x_bin.as_float();
                            // Paint draws the glyph at `locate`'s position
                            // plus a whole-pixel origin, with `locate`'s key.
                            // cosmic-text resolving it at that origin instead
                            // gives the same glyph within a subpixel bin and
                            // a pixel row: f32 rounding of the origin can
                            // change the bin, and above the origin (y < 0)
                            // its truncation toward zero moves the row.
                            for (dx, dy) in [(1, 0), (7, 3), (64, 40), (1000, 250), (-20, -40)] {
                                let moved = glyph.physical((dx as f32, run.line_y() + dy as f32));
                                let mut same = moved.cache_key;
                                same.x_bin = key.cache_key().x_bin;
                                assert_eq!(GlyphKey::new(same), key, "moved by ({dx}, {dy})");
                                assert!(
                                    (moved.y - (y + dy)).abs() <= 1,
                                    "y {} against {}",
                                    moved.y,
                                    y + dy
                                );
                                if dy < 0 {
                                    above += usize::from(moved.y != y + dy);
                                } else {
                                    flipped += usize::from(moved.y != y + dy);
                                }
                                let there = moved.x as f32 + moved.cache_key.x_bin.as_float();
                                let here = (x + dx) as f32 + bin;
                                assert!((there - here).abs() <= 0.25, "{there} against {here}");
                                flipped +=
                                    usize::from(moved.cache_key.x_bin != key.cache_key().x_bin);
                            }
                            glyphs += 1;
                            binned += usize::from(bin != 0.0);
                        }
                    }
                }
            }
        }
        assert!(glyphs > 1000, "anchor: {glyphs} glyphs");
        assert!(
            binned * 2 > glyphs,
            "anchor: most glyphs sit between pixels ({binned} of {glyphs})"
        );
        // 26 of 4,392 resolutions at the four positive origins changed bin
        // or row when this was written.
        let resolutions = glyphs * 5;
        assert!(
            flipped * 20 < resolutions,
            "{flipped} bin or row changes in {resolutions} resolutions at a moved origin"
        );
        assert!(above > 0, "anchor: the origin above moves some rows");
    }

    #[test]
    fn located_pairs_each_glyph_with_the_baseline_of_its_run() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default().font_size(16.0);
        let shaped = engine
            .shape_style("one two three four five six", &style, Some(40.0), 1.0)
            .clone();
        let runs = shaped.glyph_runs();
        assert!(runs.len() >= 3, "anchor: it wraps ({} lines)", runs.len());
        let mut last_row = None;
        for run in runs {
            assert_eq!(run.located().len(), run.glyphs().len(), "one per glyph");
            let located: Vec<_> = run.located().collect();
            let each: Vec<_> = run
                .glyphs()
                .iter()
                .map(|glyph| glyph.locate(run.line_y()))
                .collect();
            assert_eq!(located, each, "at the run's baseline");
            let row = located.first().expect("a glyph on every line").1[1];
            if let Some(last) = last_row {
                assert!(
                    row >= last + 10,
                    "each run on its own row: {row} after {last}"
                );
            }
            last_row = Some(row);
        }
    }

    #[test]
    fn only_the_lines_up_to_max_lines_are_displayed() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let text = "one two three four five six seven eight";
        let capped = TextStyle::default()
            .font_size(16.0)
            .max_lines(2)
            .overflow(TextOverflow::Clip);
        let shaped = engine.shape_style(text, &capped, Some(40.0), 1.0).clone();
        assert!(
            shaped.glyph_runs().len() > 2,
            "anchor: it wraps past two lines"
        );
        let shown = shaped.displayed_runs();
        assert_eq!(shown.len(), 2);
        assert_eq!(Some(shown[1].line_y()), shaped.last_baseline());
        let all = engine
            .shape_style(text, &capped.max_lines(0), Some(40.0), 1.0)
            .clone();
        assert_eq!(
            all.displayed_runs().len(),
            all.glyph_runs().len(),
            "control: uncapped"
        );
        let empty = engine.shape_style("", &capped, None, 1.0).clone();
        assert!(empty.displayed_runs().len() <= 1);
        assert!(
            empty
                .displayed_runs()
                .iter()
                .all(|run| run.glyphs().is_empty())
        );
        let single = TextStyle::default().font_size(16.0).single_line();
        let lines = engine.shape_style("one\ntwo", &single, None, 1.0).clone();
        assert_eq!(
            lines.displayed_runs().len(),
            1,
            "a single line over a newline"
        );
        let two = engine
            .shape_style("one\ntwo", &capped.max_lines(0), None, 1.0)
            .clone();
        assert_eq!(
            two.displayed_runs().len(),
            2,
            "control: a newline is a line"
        );
        let ellipsis = capped.overflow(TextOverflow::Ellipsis);
        let cut = engine.shape_style(text, &ellipsis, Some(40.0), 1.0).clone();
        assert_eq!(cut.displayed_runs().len(), 2, "an ellipsis at two lines");
        let rtl = engine
            .shape_style(
                "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd} \u{5d8}\u{5d5}\u{5d1}",
                &capped,
                Some(30.0),
                1.0,
            )
            .clone();
        assert!(
            rtl.glyph_runs().len() > 2,
            "anchor: the Hebrew wraps past two lines"
        );
        assert_eq!(rtl.displayed_runs().len(), 2, "right to left");
        let flat = engine
            .shape_style(text, &capped.line_height(0.2), Some(40.0), 1.0)
            .clone();
        assert_eq!(
            flat.displayed_runs().len(),
            2,
            "lines closer than their text"
        );
    }
}
