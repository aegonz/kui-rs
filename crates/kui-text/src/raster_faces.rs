//! A raster thread's faces: what turns a [`GlyphKey`] back into the face
//! it names, for one font library's table.

use std::sync::Arc;

use cosmic_text::FontSystem as CosmicFontSystem;

use crate::face_table::FaceTable;
use crate::{GlyphKey, GlyphRasterizer, RasterFont, RasterImage};

/// Why [`RasterFaces`] rasters no pixels for a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RasterError {
    /// The key is another library's (or another generation's) table: its
    /// [`GlyphKey::library_tag`] is not [`RasterFaces::library_tag`].
    OtherLibrary,
    /// The key's face index is past the table.
    UnknownFace,
    /// The face is in the table but its font did not open (a font file
    /// gone or unreadable since the library was built).
    FaceFailed,
}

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
/// of a newer table (after a font load) needs a newer `RasterFaces`; one
/// built before stays valid for the keys of its own tag.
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

    /// The tag of the table these faces are, which the keys they raster
    /// carry.
    #[must_use]
    pub const fn library_tag(&self) -> u32 {
        self.tag
    }

    /// The face `key` names, opened if it was not.
    ///
    /// # Errors
    ///
    /// When the key is another table's, its index is past this one, or its
    /// face does not open.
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

    /// Raster the glyph `key` names into `out` with `rasterizer`
    /// ([`GlyphRasterizer::rasterize_key`]). `Ok(false)`, with `out`
    /// empty, when the face has no image for the glyph.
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
    use crate::library::tests::{PLEX, tuffy};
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
    /// own tag, and a newer table's faces its own, at the same index.
    #[test]
    fn raster_faces_raster_the_keys_of_their_own_table_only() {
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
            Err(RasterError::OtherLibrary)
        );
    }
}
