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
//! [`TextEngine`]: crate::TextEngine

use std::sync::Arc;

use cosmic_text::FontSystem as CosmicFontSystem;

use crate::family::FontFamily;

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
}

impl FontLibrary {
    /// A builder with no fonts.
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

/// Builds a [`FontLibrary`]: the host's fonts, bundled font data, or both.
#[derive(Default)]
pub struct FontLibraryBuilder {
    system_fonts: bool,
    fonts: Vec<fontdb::Source>,
    default_family: Option<String>,
    locale: Option<String>,
}

impl FontLibraryBuilder {
    /// Load the host's installed fonts, with cosmic-text's default generic
    /// families and the host's locale: the font setup of `TextSystem::new`.
    #[must_use]
    pub fn system_fonts(mut self) -> Self {
        self.system_fonts = true;
        self
    }

    /// Load the faces in `data` (a `&'static [u8]` from `include_bytes!` is
    /// not copied). Data that holds no face is skipped.
    #[must_use]
    pub fn font_data(mut self, data: impl AsRef<[u8]> + Send + Sync + 'static) -> Self {
        self.fonts.push(fontdb::Source::Binary(Arc::new(data)));
        self
    }

    /// Point every generic family (sans-serif, serif, monospace, cursive,
    /// fantasy) at `family`, so text with no family and any family no face
    /// names resolve to it: with no system fonts, the only fallback.
    #[must_use]
    pub fn default_family(mut self, family: &str) -> Self {
        self.default_family = Some(family.to_owned());
        self
    }

    /// The locale fallback ordering follows. Default: the host's with system
    /// fonts, else `en-US`, so a bundled-font library shapes alike on every
    /// machine.
    #[must_use]
    pub fn locale(mut self, locale: &str) -> Self {
        self.locale = Some(locale.to_owned());
        self
    }

    /// The library. In debug builds, asserts it holds a face: cosmic-text
    /// panics at the first shape against an empty database.
    #[must_use]
    pub fn build(self) -> FontLibrary {
        let (host_locale, mut db) = if self.system_fonts {
            // `FontSystem::new` scans the host's fonts, sets cosmic's generic
            // families and reads the host's locale; nothing else of it is kept.
            let (locale, db) = CosmicFontSystem::new().into_locale_and_db();
            (Some(locale), db)
        } else {
            (None, fontdb::Database::new())
        };
        for source in self.fonts {
            db.load_font_source(source);
        }
        if let Some(family) = &self.default_family {
            db.set_sans_serif_family(family);
            db.set_serif_family(family);
            db.set_monospace_family(family);
            db.set_cursive_family(family);
            db.set_fantasy_family(family);
        }
        debug_assert!(
            !db.is_empty(),
            "FontLibrary: no face loaded; cosmic-text would panic at the first shape"
        );
        let locale = self
            .locale
            .or(host_locale)
            .unwrap_or_else(|| "en-US".to_owned());
        FontLibrary {
            db,
            locale,
            generation: 0,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const TUFFY: &[u8] = include_bytes!("../../kui-test/fonts/Tuffy.ttf");
    pub(crate) const PLEX: &[u8] = include_bytes!("../../kui-test/fonts/IBMPlexSans-Regular.ttf");
    pub(crate) const PLEX_ITALIC: &[u8] =
        include_bytes!("../../kui-test/fonts/IBMPlexSans-Italic.ttf");

    /// Tuffy alone, the deterministic face kui-test bundles.
    pub(crate) fn tuffy() -> FontLibrary {
        FontLibrary::builder()
            .font_data(TUFFY)
            .default_family("Tuffy")
            .build()
    }

    #[test]
    fn a_library_is_send_and_sync() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<FontLibrary>();
    }

    #[test]
    fn status_names_the_installed_families_only() {
        let library = FontLibrary::builder()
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
