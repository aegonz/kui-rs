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
//! A built library takes no more fonts: they go in through its builder
//! ([`FontLibraryBuilder::font_data`]), so every engine built from one
//! library holds the same faces at the same indices, and no frame checks
//! whether its library changed. An engine has no font load of its own
//! either: one would make its ids diverge from the others'. Adding a font
//! at run time, if an app ever needs it, is a new library, new engines and
//! new [`RasterFaces`], built off the frame path; glyphs cached under the
//! old library's tag are then dropped.
//!
//! Icon sets ([`FontLibraryBuilder::icon_sets`]) are faces too, for rasters
//! and [`FontLibrary::icon`] alone: a raster thread's fonts hold them, an
//! engine's do not.
//!
//! The library is built by a [`FontLibraryBuilder`], on a thread of its own
//! when the host starts ([`FontLibraryBuilder::spawn`]).
//!
//! [`TextEngine`]: crate::TextEngine

use std::sync::Arc;

use cosmic_text::FontSystem as CosmicFontSystem;
use kui_types::icon::{IconId, IconSet, IconWeight};

use crate::RasterFaces;
use crate::builder::{FontLibraryBuilder, LibraryBuild};
use crate::face_table::{FaceTable, next_tag};
use crate::family::FontFamily;
use crate::icons::{IconGlyph, Icons, LoadedSet, UnsizedIcon};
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
///
/// A built library loads no font; its builder does. The second example
/// is the first with a load added, and does not compile:
///
/// ```
/// let library = kui_text::FontLibrary::builder()
///     .system_fonts(kui_text::SystemFonts::None)
///     .font_data(include_bytes!("../fonts/Tuffy.ttf").as_slice())
///     .build();
/// assert_eq!(library.face_count(), 1);
/// ```
///
/// ```compile_fail,E0599
/// let mut library = kui_text::FontLibrary::builder()
///     .system_fonts(kui_text::SystemFonts::None)
///     .font_data(include_bytes!("../fonts/Tuffy.ttf").as_slice())
///     .build();
/// library.load_font(include_bytes!("../fonts/Tuffy.ttf").as_slice());
/// # let _ = library;
/// ```
#[derive(Clone, Debug)]
pub struct FontLibrary {
    /// Every face, the icon sets' included. Text is shaped from
    /// [`Self::text_db`].
    pub(crate) db: fontdb::Database,
    /// The faces in index order, and the tag glyph keys name it by.
    faces: Arc<FaceTable>,
    tag: u32,
    locale: String,
    pub(crate) build: LibraryBuild,
    /// The numeric tables proved for this library's faces, which every
    /// engine built from it shares.
    numeric: Arc<NumericStore>,
    /// The icon sets' tables.
    icons: Icons,
}

impl FontLibrary {
    /// A built library: `db` and `locale` as built, `icons` the icon sets
    /// loaded into it, its faces indexed in the database's order, the icon
    /// sets' after the rest.
    ///
    /// # Panics
    ///
    /// Past 65,535 faces (`MAX_FACES`), or when an icon set cannot draw
    /// its icons ([`FontLibraryBuilder::build`]).
    pub(crate) fn from_parts(
        db: fontdb::Database,
        locale: String,
        build: LibraryBuild,
        icons: &[LoadedSet],
    ) -> Self {
        // Text's faces first, so each has the same index with icon sets or
        // without: a face loaded last still takes the slot of a host face
        // curation removed, ahead of others in the database's order.
        let icon_faces: Vec<fontdb::ID> = icons.iter().flat_map(LoadedSet::faces).collect();
        let text_faces = (db.faces().map(|face| face.id)).filter(|id| !icon_faces.contains(id));
        let faces = FaceTable::of(text_faces.chain(icon_faces.iter().copied()));
        let tag = next_tag();
        Self {
            icons: Icons::new(icons, &db, &faces, tag),
            faces: Arc::new(faces),
            tag,
            db,
            locale,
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

    /// Whether `family` names a face text can use here, which an icon
    /// set's is not: a scan of the font database, meant for setup (an engine
    /// resolves each family once and keeps the answer).
    #[must_use]
    pub fn status(&self, family: FontFamily) -> FamilyStatus {
        let icons = self.icons.faces();
        let named = |face: &fontdb::FaceInfo| {
            (face.families.iter().any(|(name, _)| name == family.name()))
                && !icons.contains(&face.id)
        };
        if self.db.faces().any(named) {
            FamilyStatus::Installed
        } else {
            FamilyStatus::Missing
        }
    }

    /// Icon `id` in `weight` with an em of `em_px` device pixels
    /// ([`icon_em_px`](crate::icon_em_px)): its glyph key, its pen and its
    /// ink box, from tables made when the library was built. It reads them
    /// and nothing more, so a paint may ask on every call. `None` when the
    /// library lacks the set, the set the icon or the weight, or `em_px`
    /// is 0 or past 1,024.
    #[inline]
    #[must_use]
    pub fn icon(&self, id: IconId, weight: IconWeight, em_px: u16) -> Option<IconGlyph> {
        self.icons.glyph(self.tag, id, weight, em_px)
    }

    /// [`Self::icon`] before its size is known, for the glyph prewarm.
    pub(crate) fn unsized_icon(&self, id: IconId, weight: IconWeight) -> Option<UnsizedIcon> {
        self.icons.unsized_icon(self.tag, id, weight)
    }

    /// The icon sets held, in the order the builder was given them.
    pub fn icon_sets(&self) -> impl ExactSizeIterator<Item = &'static IconSet> + '_ {
        self.icons.sets()
    }

    /// The faces held, the icon sets' included.
    #[must_use]
    pub fn face_count(&self) -> usize {
        self.db.len()
    }

    /// How the library was built: which host fonts, how long, on which
    /// thread.
    #[must_use]
    pub const fn build_info(&self) -> &LibraryBuild {
        &self.build
    }

    /// The numeric tables of this library's faces.
    pub(crate) const fn numeric_store(&self) -> &Arc<NumericStore> {
        &self.numeric
    }

    /// The database text is shaped from: a clone of this library's without
    /// the icon sets' faces, whose other faces keep their ids. cosmic-text
    /// tries every face it holds before it gives a character up, so an icon
    /// face left in would draw private-use characters in text as icons, and
    /// would be scanned for every style.
    fn text_db(&self) -> fontdb::Database {
        let mut db = self.db.clone();
        for &face in self.icons.faces() {
            db.remove_face(face);
        }
        db
    }

    /// A cosmic-text font system text is shaped with, over
    /// [`Self::text_db`]: the face ids are this library's. It keeps
    /// [`SHAPE_PLAN_CACHE_LIMIT`](crate::SHAPE_PLAN_CACHE_LIMIT) shape
    /// plans.
    pub(crate) fn font_system(&self) -> CosmicFontSystem {
        let mut fonts =
            CosmicFontSystem::new_with_locale_and_db(self.locale.clone(), self.text_db());
        fonts.set_shape_plan_limit(crate::SHAPE_PLAN_CACHE_LIMIT);
        fonts
    }

    /// The tag of this library's face table, which every glyph key of its
    /// engines carries ([`crate::GlyphKey::library_tag`]): never 0, and
    /// shared with a clone.
    #[must_use]
    pub const fn library_tag(&self) -> u32 {
        self.tag
    }

    /// The face table and its tag.
    pub(crate) fn face_table(&self) -> (&Arc<FaceTable>, u32) {
        (&self.faces, self.tag)
    }

    /// A raster thread's faces for this library's glyph keys, text's and
    /// icons': a font system over a clone of the whole database, which
    /// opens each face the first time a key names it.
    ///
    /// It clones the database and builds a font system, which takes
    /// milliseconds for a full host library: build it on the thread that
    /// rasters, never on a frame thread.
    #[must_use]
    pub fn raster_faces(&self) -> RasterFaces {
        let fonts = CosmicFontSystem::new_with_locale_and_db(self.locale.clone(), self.db.clone());
        RasterFaces::new(fonts, Arc::clone(&self.faces), self.tag)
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

    /// A tag names one table: a clone shares its source's, and two
    /// libraries of the same fonts never share one.
    #[test]
    fn a_library_s_tag_names_one_face_table() {
        let library = tuffy();
        let other = tuffy();
        assert_ne!(library.library_tag(), 0);
        assert_ne!(library.library_tag(), other.library_tag(), "two libraries");
        let clone = library.clone();
        assert_eq!(clone.library_tag(), library.library_tag());
        assert!(Arc::ptr_eq(clone.face_table().0, library.face_table().0));
    }
}
