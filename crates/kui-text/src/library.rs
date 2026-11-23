//! The font library: one font database every owned [`TextEngine`] is built
//! from.
//!
//! A [`FontLibrary`] is immutable once built and is `Send + Sync`, so one
//! library can stand behind every window's engine. Each engine clones its
//! database, and a `fontdb::Database` clone keeps its face ids, so a face
//! has the same id in every engine built from one library: shapes, glyph
//! cache keys and raster faces can move between them.
//!
//! A glyph key names its face by its index in the library's face table,
//! under the table's tag ([`FontLibrary::library_tag`]): a tag no other
//! table in the process has, so two libraries on one device never alias.
//! A clone shares its source's table and tag. A raster thread turns a key
//! back into pixels with a [`RasterFaces`] of the library.
//!
//! A font loaded at run time goes into the library ([`FontLibrary::load_font`]),
//! which then has a new generation, and the engines are rebuilt from it.
//! Its new table keeps the old faces at their indices, after which come the
//! loaded ones, under a new tag. Loading into one engine would make its
//! ids diverge from the others', so an engine has no font load of its own.
//!
//! The library is built by a [`FontLibraryBuilder`], on a thread of its own
//! when the host starts ([`FontLibraryBuilder::spawn`]).
//!
//! [`TextEngine`]: crate::TextEngine

use std::sync::Arc;

use cosmic_text::FontSystem as CosmicFontSystem;

use crate::RasterFaces;
use crate::builder::{FontLibraryBuilder, LibraryBuild};
use crate::face_table::{FaceTable, MAX_FACES, next_tag};
use crate::family::FontFamily;
use crate::numeric::table::NumericStore;

/// Whether a family names a face in a font library.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FamilyStatus {
    /// A face in the library carries the family's name.
    Installed,
    /// No face does: text in the family shapes in a fallback face.
    Missing,
}

/// The fonts every [`TextEngine`](crate::TextEngine) is built from:
/// immutable, `Send + Sync`.
#[derive(Clone, Debug)]
pub struct FontLibrary {
    pub(crate) db: fontdb::Database,
    /// The faces in index order, and the tag glyph keys name it by.
    faces: Arc<FaceTable>,
    tag: u32,
    locale: String,
    generation: u64,
    build: LibraryBuild,
    /// The numeric tables proved for this library's faces, which every
    /// engine built from it shares.
    numeric: Arc<NumericStore>,
}

impl FontLibrary {
    /// A built library: `db` and `locale` as built, at generation 0, its
    /// faces indexed in the database's order.
    ///
    /// # Panics
    ///
    /// Past 65,535 faces (`MAX_FACES`).
    pub(crate) fn from_parts(db: fontdb::Database, locale: String, build: LibraryBuild) -> Self {
        Self {
            faces: Arc::new(FaceTable::of(db.faces().map(|face| face.id))),
            tag: next_tag(),
            db,
            locale,
            generation: 0,
            build,
            numeric: NumericStore::new(),
        }
    }

    /// A builder for a library of the curated host fonts
    /// ([`SystemFonts::Curated`](crate::SystemFonts::Curated)), to which
    /// the app adds its own.
    #[must_use]
    pub fn builder() -> FontLibraryBuilder {
        FontLibraryBuilder::default()
    }

    /// Whether `family` names a face here: a query of the font database,
    /// meant for setup (an engine resolves each family once and keeps the
    /// answer).
    #[must_use]
    pub fn status(&self, family: FontFamily) -> FamilyStatus {
        family_status(&self.db, family)
    }

    /// Load the faces in `data` at run time. Returns how many it found; when
    /// any, the generation moves and the engines built before are stale.
    /// The faces take the face table's next indices, under a new
    /// [`Self::library_tag`]. A load that would take the library past
    /// 65,535 faces loads nothing and returns 0.
    pub fn load_font(&mut self, data: impl AsRef<[u8]> + Send + Sync + 'static) -> usize {
        let ids = self
            .db
            .load_font_source(fontdb::Source::Binary(Arc::new(data)));
        if ids.is_empty() {
            return 0;
        }
        let Some(faces) = self.faces.with(self.tag, &ids) else {
            tracing::warn!(
                loaded = ids.len(),
                held = self.faces.len(),
                "a font library holds at most {MAX_FACES} faces: the font is not loaded"
            );
            for id in ids {
                self.db.remove_face(id);
            }
            return 0;
        };
        self.faces = Arc::new(faces);
        self.tag = next_tag();
        self.generation += 1;
        // The proofs run on a worker over the database as it was: the
        // rebuilt engines share a store over the new one.
        self.numeric = NumericStore::new();
        ids.len()
    }

    /// Moves on every font load that found a face. An engine built at an
    /// older generation is rebuilt (`TextEngine::library_generation`).
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The faces held.
    #[must_use]
    pub fn face_count(&self) -> usize {
        self.db.len()
    }

    /// How the library was built: which host fonts, how long, on which
    /// thread. A later [`Self::load_font`] does not change it.
    #[must_use]
    pub const fn build_info(&self) -> &LibraryBuild {
        &self.build
    }

    /// The numeric tables of this library's faces.
    pub(crate) const fn numeric_store(&self) -> &Arc<NumericStore> {
        &self.numeric
    }

    /// A cosmic-text font system over a clone of this library's database:
    /// the face ids are this library's.
    pub(crate) fn font_system(&self) -> CosmicFontSystem {
        CosmicFontSystem::new_with_locale_and_db(self.locale.clone(), self.db.clone())
    }

    /// The tag of this library's face table, which every glyph key of its
    /// engines carries ([`crate::GlyphKey::library_tag`]): never 0, shared
    /// with a clone, and new after a [`Self::load_font`] that found a
    /// face.
    #[must_use]
    pub const fn library_tag(&self) -> u32 {
        self.tag
    }

    /// The face table and its tag.
    pub(crate) fn face_table(&self) -> (&Arc<FaceTable>, u32) {
        (&self.faces, self.tag)
    }

    /// A raster thread's faces for this library's glyph keys: a font
    /// system over a clone of the database, which opens each face the
    /// first time a key names it.
    ///
    /// It clones the database and builds a font system, which takes
    /// milliseconds for a full host library: build it on the thread that
    /// rasters, never on a frame thread.
    ///
    /// Faces built after a [`Self::load_font`] also raster the keys of
    /// the tags before it, whose faces keep their indices, so a raster
    /// thread may swap to them before every engine is rebuilt; faces built
    /// before raster their own tag's keys only.
    #[must_use]
    pub fn raster_faces(&self) -> RasterFaces {
        RasterFaces::new(self.font_system(), Arc::clone(&self.faces), self.tag)
    }
}

/// Whether `family` names a face in `db`.
pub(crate) fn family_status(db: &fontdb::Database, family: FontFamily) -> FamilyStatus {
    let query = fontdb::Query {
        families: &[fontdb::Family::Name(family.name())],
        ..fontdb::Query::default()
    };
    if db.query(&query).is_some() {
        FamilyStatus::Installed
    } else {
        FamilyStatus::Missing
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const TUFFY: &[u8] = include_bytes!("../fonts/Tuffy.ttf");
    pub(crate) const PLEX: &[u8] = include_bytes!("../fonts/IBMPlexSans-Regular.ttf");
    pub(crate) const PLEX_ITALIC: &[u8] = include_bytes!("../fonts/IBMPlexSans-Italic.ttf");

    /// A builder with no host font: a test library is the same on every
    /// machine.
    pub(crate) fn bundled() -> FontLibraryBuilder {
        FontLibrary::builder().system_fonts(crate::SystemFonts::None)
    }

    /// Tuffy alone, the deterministic face this crate's tests bundle (`fonts/`).
    pub(crate) fn tuffy() -> FontLibrary {
        bundled().font_data(TUFFY).default_family("Tuffy").build()
    }

    #[test]
    fn a_library_is_send_and_sync() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<FontLibrary>();
    }

    #[test]
    fn status_names_the_installed_families_only() {
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .default_family("Tuffy")
            .build();
        assert_eq!(library.face_count(), 2);
        assert_eq!(library.status("Tuffy".into()), FamilyStatus::Installed);
        assert_eq!(
            library.status("IBM Plex Sans".into()),
            FamilyStatus::Installed
        );
        assert_eq!(
            library.status("JetBrains Mono".into()),
            FamilyStatus::Missing
        );
        assert_eq!(
            library.status(FontFamily::OVERFLOW),
            FamilyStatus::Missing,
            "the overflow family names no face"
        );
    }

    #[test]
    fn a_load_that_finds_a_face_moves_the_generation() {
        let mut library = tuffy();
        assert_eq!(library.generation(), 0);
        assert_eq!(library.load_font(b"not a font".as_slice()), 0);
        assert_eq!(library.generation(), 0, "no face, no new generation");
        assert_eq!(library.load_font(PLEX), 1);
        assert_eq!(library.generation(), 1);
        assert_eq!(
            library.status("IBM Plex Sans".into()),
            FamilyStatus::Installed
        );
    }

    /// A tag names one table: a clone shares its source's, a load that
    /// finds a face takes a new one and keeps every face at its index, and
    /// two libraries of the same fonts never share one.
    #[test]
    fn a_library_s_tag_names_one_face_table() {
        let mut library = tuffy();
        let other = tuffy();
        assert_ne!(library.library_tag(), 0);
        assert_ne!(library.library_tag(), other.library_tag(), "two libraries");
        let clone = library.clone();
        assert_eq!(clone.library_tag(), library.library_tag());
        assert!(Arc::ptr_eq(clone.face_table().0, library.face_table().0));
        let before = Arc::clone(library.face_table().0);
        assert_eq!(library.load_font(b"not a font".as_slice()), 0);
        assert_eq!(
            library.library_tag(),
            clone.library_tag(),
            "no face, no tag"
        );
        assert_eq!(library.load_font(PLEX), 1);
        let (after, tag) = library.face_table();
        assert_ne!(tag, clone.library_tag(), "a load takes a new tag");
        assert_eq!(after.len(), before.len() + 1);
        for index in 0..u16::try_from(before.len()).expect("a few faces") {
            assert_eq!(after.id_of(index), before.id_of(index), "kept at {index}");
        }
        let plex = after.id_of(1).expect("the loaded face");
        assert!(library.db.face(plex).is_some_and(|face| {
            face.families
                .iter()
                .any(|(name, _)| name == "IBM Plex Sans")
        }));
        assert_eq!(
            clone.face_table().0.len(),
            before.len(),
            "the clone keeps its own"
        );
    }

    /// A load that would pass the table's bound loads nothing: its faces
    /// leave the database, and the tag, table and generation stay.
    #[test]
    fn a_load_past_the_face_bound_is_rolled_back() {
        let mut library = tuffy();
        let tuffy = library.face_table().0.id_of(0).expect("Tuffy");
        library.faces = Arc::new(FaceTable::of(std::iter::repeat_n(tuffy, MAX_FACES)));
        let (table, tag) = (Arc::clone(&library.faces), library.library_tag());
        let held = library.db.len();
        assert_eq!(library.load_font(PLEX), 0);
        assert_eq!(library.db.len(), held, "the loaded face is removed");
        assert_eq!(
            library.status("IBM Plex Sans".into()),
            FamilyStatus::Missing
        );
        assert!(Arc::ptr_eq(library.face_table().0, &table));
        assert_eq!((library.library_tag(), library.generation()), (tag, 0));
    }
}
