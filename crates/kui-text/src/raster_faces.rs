//! A raster thread's faces: what turns a [`GlyphKey`] back into the face
//! it names, for one font library's table.

use std::sync::Arc;

use cosmic_text::FontSystem as CosmicFontSystem;

use crate::face_table::FaceTable;
use crate::{GlyphKey, GlyphRasterizer, RasterFont, RasterImage};

/// Why [`RasterFaces`] rasters no pixels for a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RasterError {
    /// The key is another library's table, or a newer one's: its
    /// [`GlyphKey::library_tag`] is neither [`RasterFaces::library_tag`]
    /// nor the tag of a table this one grew from.
    OtherLibrary,
    /// The key's face index is past its table.
    UnknownFace,
    /// The face is in the table but its font did not open (a font file
    /// gone or unreadable since the library was built).
    FaceFailed,
}

impl std::fmt::Display for RasterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OtherLibrary => "the glyph key is another font library's",
            Self::UnknownFace => "the glyph key names a face past its face table",
            Self::FaceFailed => "the glyph key's face did not open",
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
/// raster thread needs one of its own rather than an engine's faces. A key
/// of a newer table (after a font load) needs a newer `RasterFaces`, which
/// also rasters the keys of the tables its table grew from (their faces
/// keep their indices), so a worker may swap to it before every engine is
/// rebuilt; one built before stays valid for the keys of its own tag.
pub struct RasterFaces {
    fonts: CosmicFontSystem,
    table: Arc<FaceTable>,
    tag: u32,
    /// By face index: a face opens once, at any weight; the weight a key
    /// asks for is applied when it is rastered.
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

    /// The tag of the table these faces are. They raster the keys of this
    /// tag and of the tables it grew from ([`Self::font`]).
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
        let index = key.face_index();
        if key.library_tag() != self.tag {
            let held = self
                .table
                .grew_from(key.library_tag())
                .ok_or(RasterError::OtherLibrary)?;
            if usize::from(index) >= held {
                return Err(RasterError::UnknownFace);
            }
        }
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
    /// # Errors
    ///
    /// As [`Self::font`]'s.
    pub fn rasterize(
        &mut self,
        key: GlyphKey,
        rasterizer: &mut GlyphRasterizer,
        out: &mut RasterImage,
    ) -> Result<bool, RasterError> {
        let font = self.font(key)?;
        Ok(rasterizer.rasterize_key(font, key, out))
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
    use crate::library::tests::{PLEX, PLEX_ITALIC, tuffy};
    use crate::{TextEngine, TextStyle};

    /// The first key of a shape of "A" in `library`'s default family.
    fn key_of(library: &crate::FontLibrary) -> GlyphKey {
        let mut engine = TextEngine::new(library);
        let shaped = engine.shape_style("A", &TextStyle::default().font_size(20.0), None, 1.0);
        let run = shaped.glyph_runs().first().expect("a run");
        run.located().next().expect("a glyph").0
    }

    /// A key of another table is refused, as is an index past the table;
    /// a load leaves the faces built before rastering the keys of their
    /// own tag, and a newer table's faces both its own and the older
    /// table's, at the same index.
    #[test]
    fn raster_faces_raster_the_keys_of_their_table_and_its_ancestors_only() {
        let mut library = tuffy();
        let key = key_of(&library);
        assert_eq!(key.library_tag(), library.library_tag());
        let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
        let mut faces = library.raster_faces();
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

        assert_eq!(library.load_font(PLEX), 1);
        let renewed = key_of(&library);
        assert_ne!(renewed.library_tag(), key.library_tag(), "a new table");
        assert_eq!(renewed.face_index(), key.face_index(), "the same index");
        assert_eq!(renewed.to_bits()[1..], key.to_bits()[1..], "the same glyph");
        assert_eq!(faces.rasterize(key, &mut rasterizer, &mut image), Ok(true));
        assert_eq!(
            faces.rasterize(renewed, &mut rasterizer, &mut image),
            Err(RasterError::OtherLibrary)
        );
        let mut newer = library.raster_faces();
        assert_eq!(newer.library_tag(), renewed.library_tag());
        assert_eq!(
            newer.rasterize(renewed, &mut rasterizer, &mut image),
            Ok(true)
        );
        assert_eq!(
            newer.rasterize(key, &mut rasterizer, &mut image),
            Ok(true),
            "a key of the table it grew from"
        );
        // Index 1 is the loaded face: past the older table, though not
        // past this one.
        let loaded = |key: GlyphKey| {
            let mut words = key.to_bits();
            words[1] = 1 << 16 | words[1] & 0xffff;
            GlyphKey::from_bits(words).expect("well-formed words")
        };
        assert!(newer.font(loaded(renewed)).is_ok());
        assert_eq!(
            newer.font(loaded(key)).err(),
            Some(RasterError::UnknownFace)
        );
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

    /// Two clones that each load a different font take different tags, at
    /// whose index 1 are different faces (under one font-database id, as
    /// each clone's database hands out the same next id): each one's faces
    /// raster the keys of the table they shared, and refuse the other's
    /// new keys, at index 0 and at the loaded index 1.
    #[test]
    fn clones_that_load_apart_refuse_each_other_s_keys() {
        let mut first = tuffy();
        let shared = key_of(&first);
        let mut second = first.clone();
        assert_eq!(first.load_font(PLEX), 1);
        assert_eq!(second.load_font(PLEX_ITALIC), 1);
        let (first_table, first_tag) = first.face_table();
        let (second_table, second_tag) = second.face_table();
        assert_ne!(first_tag, second_tag);
        let name = |library: &crate::FontLibrary, table: &FaceTable| {
            let id = table.id_of(1).expect("the loaded face");
            library
                .db
                .face(id)
                .map(|face| face.post_script_name.clone())
        };
        assert_ne!(name(&first, first_table), name(&second, second_table));
        let (first_key, second_key) = (key_of(&first), key_of(&second));
        assert_eq!(first_key.to_bits()[1..], second_key.to_bits()[1..]);
        let loaded = |key: GlyphKey| {
            let mut words = key.to_bits();
            words[1] = 1 << 16 | words[1] & 0xffff;
            GlyphKey::from_bits(words).expect("well-formed words")
        };
        let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
        for (mut faces, own, others) in [
            (first.raster_faces(), first_key, second_key),
            (second.raster_faces(), second_key, first_key),
        ] {
            assert_eq!(faces.rasterize(own, &mut rasterizer, &mut image), Ok(true));
            assert_eq!(
                faces.rasterize(shared, &mut rasterizer, &mut image),
                Ok(true)
            );
            assert_eq!(
                faces.rasterize(others, &mut rasterizer, &mut image),
                Err(RasterError::OtherLibrary)
            );
            assert!(faces.font(loaded(own)).is_ok());
            assert_eq!(
                faces.font(loaded(others)).err(),
                Some(RasterError::OtherLibrary)
            );
        }
    }
}
