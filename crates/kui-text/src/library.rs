//! The font library: one font database every owned [`TextEngine`] is built
//! from.
//!
//! A [`FontLibrary`] is immutable once built and is `Send + Sync`, so one
//! library can stand behind every window's engine. Each engine clones its
//! database, and a `fontdb::Database` clone keeps its face ids, so a face
//! has the same id in every engine built from one library: shapes, glyph
//! cache keys and raster faces can move between them.
//!
//! A font loaded at run time goes into the library ([`FontLibrary::load_font`]),
//! which then has a new generation, and the engines are rebuilt from it.
//! Loading into one engine would make its ids diverge from the others', so
//! an engine has no font load of its own.
//!
//! The library is built by a [`FontLibraryBuilder`], on a thread of its own
//! when the host starts ([`FontLibraryBuilder::spawn`]).
//!
//! [`TextEngine`]: crate::TextEngine

use std::sync::Arc;

use cosmic_text::FontSystem as CosmicFontSystem;

use crate::builder::{FontLibraryBuilder, LibraryBuild};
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
    locale: String,
    generation: u64,
    build: LibraryBuild,
    /// The numeric tables proved for this library's faces, which every
    /// engine built from it shares.
    numeric: Arc<NumericStore>,
}

impl FontLibrary {
    /// A built library: `db` and `locale` as built, at generation 0.
    pub(crate) fn from_parts(db: fontdb::Database, locale: String, build: LibraryBuild) -> Self {
        Self {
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
    pub fn load_font(&mut self, data: impl AsRef<[u8]> + Send + Sync + 'static) -> usize {
        let faces = self
            .db
            .load_font_source(fontdb::Source::Binary(Arc::new(data)))
            .len();
        if faces > 0 {
            self.generation += 1;
            // The proofs run on a worker over the database as it was: the
            // rebuilt engines share a store over the new one.
            self.numeric = NumericStore::new();
        }
        faces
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
}
