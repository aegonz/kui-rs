//! A raster thread's faces: what turns a [`GlyphKey`] back into the face
//! it names, for one font library's table.

use std::sync::Arc;

use cosmic_text::FontSystem as CosmicFontSystem;

use crate::face_table::FaceTable;
use crate::{GlyphKey, GlyphRasterizer, RasterFont, RasterImage};

/// Why [`RasterFaces`] rasters no pixels for a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RasterError {
    /// The key is another library's: its [`GlyphKey::library_tag`] is not
    /// [`RasterFaces::library_tag`].
    OtherLibrary,
    /// The key's face index is past its table.
    UnknownFace,
    /// The face is in the table but its font did not open (a font file
    /// gone or unreadable since the library was built).
    FaceFailed,
    /// A colour bitmap glyph KUI cannot draw, counted and drawn as
    /// nothing: an sbix or CBDT record it does not read (an sbix graphic
    /// type, a `dupe` or `flip` past one level, an index subtable or image
    /// format KUI does not read, a raw 32-bit CBDT bitmap, a PNG in a
    /// strike of 1 to 8 bits a pixel), a record that runs past its table
    /// or holds fewer bytes than its bitmap, an image, or the box it draws
    /// into, past 1024 px on a side, a PNG longer than its size allows (at
    /// most 1 MiB), or a PNG that does not decode to its header's size.
    ColorFailed,
}

impl std::fmt::Display for RasterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OtherLibrary => "the glyph key is another font library's",
            Self::UnknownFace => "the glyph key names a face past its face table",
            Self::FaceFailed => "the glyph key's face did not open",
            Self::ColorFailed => "the colour glyph's image could not be drawn",
        })
    }
}

impl std::error::Error for RasterError {}

/// A face as a raster thread holds it.
#[derive(Clone)]
enum Face {
    Unopened,
    Open(RasterFont),
    Failed,
}

/// The faces of one font library's table, for a raster thread
/// ([`crate::FontLibrary::raster_faces`]).
///
/// A font system over a clone of the library's database, which opens each
/// face the first time a key names it and keeps it. `Send`, not `Sync`:
/// one raster thread owns it.
///
/// Host faces are font files, which only a font system can open, so a
/// raster thread needs one of its own rather than an engine's faces.
pub struct RasterFaces {
    fonts: CosmicFontSystem,
    table: Arc<FaceTable>,
    tag: u32,
    /// By face index: a face opens once, at any weight; the weight a key
    /// carries is applied when it is rastered.
    faces: Vec<Face>,
}

impl RasterFaces {
    pub(crate) fn new(fonts: CosmicFontSystem, table: Arc<FaceTable>, tag: u32) -> Self {
        Self {
            faces: vec![Face::Unopened; table.len()],
            fonts,
            table,
            tag,
        }
    }

    /// The tag of the table these faces are: they raster the keys of this
    /// tag only ([`Self::font`]).
    #[must_use]
    pub const fn library_tag(&self) -> u32 {
        self.tag
    }

    /// The face `key` names, opened if it was not.
    ///
    /// # Errors
    ///
    /// When the key is another table's, its index is past its table, or
    /// its face does not open.
    pub fn font(&mut self, key: GlyphKey) -> Result<&RasterFont, RasterError> {
        if key.library_tag() != self.tag {
            return Err(RasterError::OtherLibrary);
        }
        let index = key.face_index();
        let (Some(slot), Some(id)) = (
            self.faces.get_mut(usize::from(index)),
            self.table.id_of(index),
        ) else {
            return Err(RasterError::UnknownFace);
        };
        if matches!(slot, Face::Unopened) {
            *slot = self
                .fonts
                .get_font(id, fontdb::Weight(key.weight()))
                .map_or(Face::Failed, |font| Face::Open(RasterFont(font)));
        }
        match slot {
            Face::Open(font) => Ok(font),
            Face::Failed => Err(RasterError::FaceFailed),
            Face::Unopened => unreachable!("opened above"),
        }
    }

    /// Raster the glyph `key` names into `out` with `rasterizer`, as
    /// cosmic-text's `SwashCache::get_image_uncached` does. `Ok(false)`,
    /// with `out` empty, when the face has no image for the glyph; a glyph
    /// that draws nothing (a space) may still give `Ok(true)` and an image
    /// of no width or height. The image's top-left corner is at the glyph's
    /// whole-pixel position ([`crate::GlyphRun::located`]) plus
    /// [`RasterImage::offset`].
    ///
    /// A colour glyph comes out RGBA ([`RasterImage::is_color`]), except
    /// one from a CBDT strike of 1 to 8 bits a pixel, which comes out as
    /// coverage, as an outline does.
    ///
    /// # Errors
    ///
    /// As [`Self::font`]'s, and [`RasterError::ColorFailed`] for a colour
    /// glyph KUI cannot draw, or one of a colour bitmap face spent in
    /// `rasterizer` (three of its colour bitmaps decoded slowly, by the
    /// clock it was given, or 16 did not decode: F-783).
    pub fn rasterize(
        &mut self,
        key: GlyphKey,
        rasterizer: &mut GlyphRasterizer,
        out: &mut RasterImage,
    ) -> Result<bool, RasterError> {
        let font = self.font(key)?;
        rasterizer
            .rasterize_key(font, key, out)
            .map_err(|crate::raster::ColorFailed| RasterError::ColorFailed)
    }
}

impl std::fmt::Debug for RasterFaces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RasterFaces")
            .field("tag", &self.tag)
            .field("faces", &self.faces.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::tuffy;
    use crate::{TextEngine, TextStyle};

    /// The first key of a shape of "A" in `library`'s default family.
    fn key_of(library: &crate::FontLibrary) -> GlyphKey {
        let mut engine = TextEngine::new(library);
        let shaped = engine.shape_style("A", &TextStyle::default().font_size(20.0), None, 1.0);
        let run = shaped.glyph_runs().first().expect("a run");
        run.located().next().expect("a glyph").0
    }

    /// A key of another library's table is refused, as is an index past
    /// the table.
    #[test]
    fn raster_faces_raster_the_keys_of_their_own_table_only() {
        let library = tuffy();
        let key = key_of(&library);
        assert_eq!(key.library_tag(), library.library_tag());
        let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
        let mut faces = library.raster_faces();
        assert_eq!(faces.library_tag(), library.library_tag());
        assert_eq!(faces.rasterize(key, &mut rasterizer, &mut image), Ok(true));
        let other = tuffy();
        assert_eq!(
            other
                .raster_faces()
                .rasterize(key, &mut rasterizer, &mut image),
            Err(RasterError::OtherLibrary)
        );
        let mut words = key.to_bits();
        words[1] |= 0x00ff_0000;
        let past = GlyphKey::from_bits(words).expect("well-formed words");
        assert_eq!(faces.font(past).err(), Some(RasterError::UnknownFace));
    }

    /// A face in the table whose font does not open is refused, each time.
    #[test]
    fn a_face_that_does_not_open_is_refused() {
        let library = tuffy();
        let key = key_of(&library);
        let table = Arc::new(FaceTable::of([fontdb::ID::dummy()]));
        let mut faces = RasterFaces::new(library.font_system(), table, library.library_tag());
        let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
        for _ in 0..2 {
            assert_eq!(
                faces.rasterize(key, &mut rasterizer, &mut image),
                Err(RasterError::FaceFailed)
            );
        }
    }

    /// One open face rasters every weight of a variable face: `System
    /// Font` (`.SF NS`, a font file) at regular and bold, with a static
    /// face between them on one rasterizer, draws what cosmic-text's
    /// `SwashCache` draws for each key, and its weights differ.
    #[cfg(target_os = "macos")]
    #[test]
    fn one_open_variable_face_rasters_every_weight() {
        use cosmic_text::{FontSystem, SwashCache};

        use crate::style::FontWeight;

        let library = crate::FontLibrary::builder()
            .system_fonts(crate::SystemFonts::Curated)
            .app_family("System Font")
            .app_family("Menlo")
            .build();
        let mut engine = TextEngine::new(&library);
        let base = TextStyle::default().font_size(24.0);
        let styles = [
            base.font_family("System Font"),
            base.font_family("Menlo"),
            base.font_family("System Font").weight(FontWeight::Bold),
        ];
        let keys: Vec<Vec<GlyphKey>> = styles
            .iter()
            .map(|style| {
                let shaped = engine.shape_style("Rag", style, None, 1.0);
                shaped
                    .glyph_runs()
                    .iter()
                    .flat_map(|run| run.located().map(|(key, _)| key))
                    .collect()
            })
            .collect();
        assert_eq!(keys[0].len(), 3);
        for (regular, bold) in keys[0].iter().zip(&keys[2]) {
            assert_eq!(
                (regular.face_index(), regular.glyph_id()),
                (bold.face_index(), bold.glyph_id()),
                "one face, one glyph"
            );
            assert_eq!((regular.weight(), bold.weight()), (400, 700));
        }
        let mut faces = library.raster_faces();
        let mut reference_fonts =
            FontSystem::new_with_locale_and_db("en-US".into(), library.db.clone());
        let mut rasterizer = GlyphRasterizer::new();
        let mut image = RasterImage::new();
        let mut drawn: Vec<Vec<u8>> = Vec::new();
        for key in keys.iter().flatten() {
            assert_eq!(
                faces.rasterize(*key, &mut rasterizer, &mut image),
                Ok(true),
                "{key:?}"
            );
            let id = faces.table.id_of(key.face_index()).expect("in the table");
            let theirs = SwashCache::new()
                .get_image_uncached(&mut reference_fonts, key.cache_key(id))
                .expect("a glyph image");
            let (a, b) = (image.0.placement, theirs.placement);
            assert_eq!(
                (a.left, a.top, a.width, a.height, image.0.content),
                (b.left, b.top, b.width, b.height, theirs.content),
                "{key:?}"
            );
            assert!(image.0.data == theirs.data, "{key:?}: pixels differ");
            drawn.push(image.0.data.clone());
        }
        assert!(
            drawn[..3]
                .iter()
                .zip(&drawn[6..])
                .all(|(regular, bold)| regular != bold),
            "anchor: bold draws other pixels"
        );
    }
}
