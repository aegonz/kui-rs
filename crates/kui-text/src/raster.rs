//! Glyph rasterization from handed-over font handles, with no engine.
//!
//! A [`TextEngine`](crate::TextEngine) hands its resolved faces out as a
//! [`RasterFonts`] snapshot; a raster thread keeps a [`GlyphRasterizer`] of
//! its own and rasterizes any glyph cache key against them, with no
//! `FontSystem` and no lock.

use std::sync::Arc;

use cosmic_text::{CacheKey, CacheKeyFlags, SwashImage};
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Angle, Format, Transform, Vector};

/// A face as glyph cache keys name it: its font-database id and weight.
/// Equal in every engine built from one
/// [`FontLibrary`](crate::FontLibrary).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FaceKey {
    /// The face's font-database id.
    pub id: fontdb::ID,
    /// The weight a variable face is instanced at.
    pub weight: fontdb::Weight,
}

impl FaceKey {
    /// The face a glyph cache key names.
    #[must_use]
    pub const fn of(key: &CacheKey) -> Self {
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
}

#[cfg(test)]
mod tests {
    use cosmic_text::{FontSystem, SwashCache};

    use super::*;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY};
    use crate::{FontLibrary, TextEngine, TextStyle};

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
        let library = FontLibrary::builder()
            .font_data(TUFFY)
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .default_family("Tuffy")
            .build();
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
}
