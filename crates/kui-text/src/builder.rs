//! Building a [`FontLibrary`], off the frame threads.
//!
//! [`FontLibraryBuilder::spawn`] builds the library on a `kui-fonts` thread
//! at user-initiated QoS (a window's first frame waits on it) while the
//! host makes its GPU device, and each window's UI thread takes it with
//! [`PendingLibrary::wait`] before its first frame. The build is measured
//! once ([`FontLibrary::build_info`]). This is start-up code: it reads the
//! clock and waits on a once-cell, which the engine's own files may not
//! (`engine_api_gate`).

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use cosmic_text::FontSystem as CosmicFontSystem;
use kui_types::icon::IconSet;

use crate::icons;
use crate::library::FontLibrary;
use crate::qos;

/// The name of the thread [`FontLibraryBuilder::spawn`] builds on.
pub const FONTS_THREAD: &str = "kui-fonts";

/// The families on cosmic-text 0.19.0's macOS fallback list, whose faces
/// [`SystemFonts::Curated`] keeps.
///
/// The list is `cosmic-text-0.19.0/src/font/fallback/macos.rs`'s: the
/// common list, then every script's, for every locale; `.LastResort` is
/// forbidden there and left out. A test checks it against cosmic's own, so
/// an upgrade that changes it fails.
#[cfg(target_os = "macos")]
pub const CURATED_FALLBACK_FAMILIES: &[&str] = &[
    ".SF NS",
    "Menlo",
    "Apple Color Emoji",
    "Geneva",
    "Arial Unicode MS",
    "Hiragino Sans",
    "Apple SD Gothic Neo",
    "PingFang HK",
    "PingFang TC",
    "PingFang SC",
    "Noto Sans Adlam",
    "Geeza Pro",
    "Noto Sans Armenian",
    "Bangla Sangam MN",
    "Noto Sans Buhid",
    "Euphemia UCAS",
    "Noto Sans Chakma",
    "Devanagari Sangam MN",
    "Kefa",
    "Noto Sans Gothic",
    "Grantha Sangam MN",
    "Gujarati Sangam MN",
    "Gurmukhi Sangam MN",
    "Noto Sans Hanunoo",
    "Arial",
    "Noto Sans Javanese",
    "Noto Sans Kannada",
    "Khmer Sangam MN",
    "Lao Sangam MN",
    "Malayalam Sangam MN",
    "Noto Sans Mongolian",
    "Noto Sans Myanmar",
    "Noto Sans Oriya",
    "Sinhala Sangam MN",
    "Noto Sans Syriac",
    "Noto Sans Tagalog",
    "Noto Sans Tagbanwa",
    "Noto Sans Tai Le",
    "Noto Sans Tai Tham",
    "Noto Sans Tai Viet",
    "InaiMathi",
    "Telugu Sangam MN",
    "Noto Sans Thaana",
    "Ayuthaya",
    "Kailasa",
    "Noto Sans Tifinagh",
    "Noto Sans Vai",
    "Noto Sans Yi",
];

/// The families [`SystemFonts::Curated`] keeps for fallback: none is
/// known off macOS, where `Curated` keeps every face.
#[cfg(not(target_os = "macos"))]
pub const CURATED_FALLBACK_FAMILIES: &[&str] = &[];

/// The symbol families [`SystemFonts::Curated`] keeps besides the fallback
/// list. Apple Symbols is one face.
///
/// cosmic-text's list has no symbol face, and every installed face is its
/// last fallback, so without these a curated library draws arrows and
/// technical symbols such as `⟳` and `⟶` as missing glyphs where
/// [`SystemFonts::All`] finds them.
#[cfg(target_os = "macos")]
pub const CURATED_SYMBOL_FAMILIES: &[&str] = &["Apple Symbols"];

/// The symbol families [`SystemFonts::Curated`] keeps: none off macOS,
/// where `Curated` keeps every face.
#[cfg(not(target_os = "macos"))]
pub const CURATED_SYMBOL_FAMILIES: &[&str] = &[];

/// Which of the host's installed fonts a [`FontLibrary`] loads.
///
/// The choice is a trade between each window's start-up and in-frame
/// cost on one side and glyph coverage on the other. Every engine scans
/// its library's faces once per declared style before its first frame, and
/// once inside a frame for each style no declaration named. The library
/// build itself costs the same either way: curation scans every host face,
/// then drops the ones it does not keep. Smoke figures from the owner's
/// Mac, taken on a loaded machine (load average 4-28), per window:
///
/// | | faces | prewarm of the default declaration | first shape of an undeclared style |
/// |---|---|---|---|
/// | `Curated` | 107 | 1.4-1.9 ms | 0.50-0.67 ms |
/// | `All` | 889 | 12-18 ms (over one 120 Hz refresh) | 4.6-5.9 ms |
///
/// `Curated` is the default. Its cost: text needing a glyph that neither
/// the app's faces, a family on the macOS fallback list nor Apple Symbols
/// has draws as a missing glyph, where `All` would find it in another
/// installed family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SystemFonts {
    /// The faces of the families the app names
    /// ([`FontLibraryBuilder::app_family`],
    /// [`FontLibraryBuilder::default_family`]), of the sans-serif and
    /// monospace generic families, of the families on cosmic-text's macOS
    /// fallback list ([`CURATED_FALLBACK_FAMILIES`]) and of Apple Symbols
    /// ([`CURATED_SYMBOL_FAMILIES`]): faster window start-up (each
    /// window's prewarm) and a smaller in-frame stall for undeclared
    /// styles, and no glyphs from any other installed family. Off macOS,
    /// where no fallback list is known, it keeps every face. The default.
    #[default]
    Curated,
    /// Every installed face (889 on the owner's Mac, measured): full
    /// fallback coverage, and a font-match scan per style that walks them
    /// all.
    All,
    /// No host font: only the font data the app bundles.
    None,
}

/// How a [`FontLibrary`] was built, measured once by the thread that built
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryBuild {
    /// Which host fonts it loaded.
    pub system_fonts: SystemFonts,
    /// The whole build.
    pub elapsed: Duration,
    /// Of which, the host font scan: directory walk and face parse.
    pub system_scan: Duration,
    /// Of which, dropping the faces [`SystemFonts::Curated`] does not keep.
    pub curate: Duration,
    /// Host faces the scan found.
    pub system_faces: usize,
    /// Faces the library holds: the host faces kept, the bundled ones and
    /// the icon sets'.
    pub faces: usize,
    /// The building thread's name: [`FONTS_THREAD`] for
    /// [`FontLibraryBuilder::spawn`].
    pub thread_name: Option<Box<str>>,
    /// Whether that thread ran at user-initiated QoS (macOS only).
    pub user_initiated: bool,
}

/// Builds a [`FontLibrary`]: the host's fonts, bundled font data, or both.
///
/// By default it loads the curated host fonts ([`SystemFonts::default`]);
/// a library of bundled data alone, the same on every machine, takes
/// [`SystemFonts::None`].
#[derive(Default)]
pub struct FontLibraryBuilder {
    system: SystemFonts,
    fonts: Vec<fontdb::Source>,
    icon_sets: Vec<&'static IconSet>,
    app_families: Vec<String>,
    default_family: Option<String>,
    locale: Option<String>,
}

impl FontLibraryBuilder {
    /// Which host fonts to load (default: [`SystemFonts::Curated`]), with
    /// cosmic-text's default generic families and the host's locale.
    #[must_use]
    pub fn system_fonts(mut self, fonts: SystemFonts) -> Self {
        self.system = fonts;
        self
    }

    /// An installed family the app names: [`SystemFonts::Curated`] keeps
    /// its faces.
    #[must_use]
    pub fn app_family(mut self, family: &str) -> Self {
        self.app_families.push(family.to_owned());
        self
    }

    /// Load the faces in `data` (a `&'static [u8]` from `include_bytes!` is
    /// not copied). Data that holds no face is skipped.
    #[must_use]
    pub fn font_data(mut self, data: impl AsRef<[u8]> + Send + Sync + 'static) -> Self {
        self.fonts.push(fontdb::Source::Binary(Arc::new(data)));
        self
    }

    /// Add icon sets. Each weight's face loads for rasters and for
    /// [`FontLibrary::icon`], and never for text, so no character falls
    /// back to an icon. A set given twice (the same `static`) is one set.
    ///
    /// Give each weight a static face of its own: a variable face is drawn
    /// at weight 400 in every slot.
    ///
    /// The build panics, naming the set, when a set cannot draw its icons
    /// ([`Self::build`] lists the cases).
    #[must_use]
    pub fn icon_sets(mut self, sets: &[&'static IconSet]) -> Self {
        for &set in sets {
            if !self.icon_sets.iter().any(|held| std::ptr::eq(*held, set)) {
                self.icon_sets.push(set);
            }
        }
        self
    }

    /// Point every generic family (sans-serif, serif, monospace, cursive,
    /// fantasy) at `family`, so text with no family and any family no face
    /// names resolve to it: with no system fonts, the only fallback.
    /// [`SystemFonts::Curated`] keeps its faces.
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

    /// The library, built on the calling thread. In debug builds, asserts
    /// it holds a face text can shape with: cosmic-text panics at the first
    /// shape against an empty database.
    ///
    /// # Panics
    ///
    /// When an icon set ([`Self::icon_sets`]) cannot draw its icons,
    /// naming the set, and the weight where one face is at fault:
    ///
    /// - two different sets share an id, or there are more than 255 sets;
    /// - a set has no face;
    /// - a face's data is not one font with a family name and a PostScript
    ///   name, or the font does not open or has no outlines;
    /// - a face carries a colour table (`COLR`, `sbix`, `CBDT`, `CBLC` or
    ///   `SVG `): an icon is drawn in one ink;
    /// - a face lacks one of the set's code points, or its glyph's outline
    ///   does not read or reaches past 16-bit units (a glyph with no
    ///   contour is an icon with no ink);
    /// - a face has no `head` or `hhea` table, or fewer than 16 units per
    ///   em;
    /// - a face's `hhea` ascent less its `hhea` descent is not its units
    ///   per em, so the em square would not be the box an icon is centred
    ///   by;
    /// - two faces of one set differ in units per em or ascent, so a
    ///   change of weight would move the icon.
    #[must_use]
    pub fn build(self) -> FontLibrary {
        let started = Instant::now();
        let (host_locale, mut db) = if self.system == SystemFonts::None {
            (None, fontdb::Database::new())
        } else {
            // `FontSystem::new` scans the host's fonts, sets cosmic's generic
            // families and reads the host's locale; nothing else of it is kept.
            let (locale, db) = CosmicFontSystem::new().into_locale_and_db();
            (Some(locale), db)
        };
        let system_scan = started.elapsed();
        let system_faces = db.len();
        let curate = if self.system == SystemFonts::Curated {
            let curating = Instant::now();
            curate(&mut db, &self.app_families, self.default_family.as_deref());
            curating.elapsed()
        } else {
            Duration::ZERO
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
        let icon_faces = icons::load(&mut db, &self.icon_sets);
        let locale = self
            .locale
            .or(host_locale)
            .unwrap_or_else(|| "en-US".to_owned());
        let build = LibraryBuild {
            system_fonts: self.system,
            elapsed: started.elapsed(),
            system_scan,
            curate,
            system_faces,
            faces: db.len(),
            thread_name: std::thread::current().name().map(Box::from),
            user_initiated: qos::current_thread_is_user_initiated(),
        };
        let mut library = FontLibrary::from_parts(db, locale, build, &icon_faces);
        // The icon tables are part of the build.
        library.build.elapsed = started.elapsed();
        library
    }

    /// Build the library on a new [`FONTS_THREAD`] thread at user-initiated
    /// QoS and return at once: the one call a host makes at start-up
    /// (`FontLibrary::builder().spawn()`, plus the app's fonts), before it
    /// creates its GPU device. Each window's UI thread then takes the
    /// library with [`PendingLibrary::wait`], builds its engine
    /// ([`TextEngine::new`](crate::TextEngine::new)) and prewarms it
    /// ([`TextEngine::prewarm`](crate::TextEngine::prewarm)) before its
    /// first frame.
    ///
    /// # Panics
    ///
    /// When the thread cannot be spawned, as `std::thread::spawn` does.
    #[must_use]
    pub fn spawn(self) -> PendingLibrary {
        let slot: Arc<OnceLock<BuildResult>> = Arc::default();
        let filled = Arc::clone(&slot);
        std::thread::Builder::new()
            .name(FONTS_THREAD.to_owned())
            .spawn(move || {
                if !qos::set_current_thread_user_initiated() {
                    tracing::debug!("the kui-fonts thread keeps its default QoS class");
                }
                let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.build()))
                    .map(Arc::new)
                    .map_err(|payload| panic_message(payload.as_ref()));
                let _ = filled.set(built);
            })
            .expect("spawn the kui-fonts thread");
        PendingLibrary { slot }
    }
}

/// A finished build: the library, or the message of the panic that ended it.
type BuildResult = Result<Arc<FontLibrary>, Box<str>>;

/// A [`FontLibrary`] being built on the [`FONTS_THREAD`] thread
/// ([`FontLibraryBuilder::spawn`]). Cheap to clone: each window holds one.
#[derive(Clone)]
pub struct PendingLibrary {
    slot: Arc<OnceLock<BuildResult>>,
}

impl PendingLibrary {
    /// The library, once built: blocks until the build ends. A window's
    /// UI thread calls it before its first frame.
    ///
    /// # Panics
    ///
    /// When the build panicked, with that panic's message.
    pub fn wait(&self) -> &Arc<FontLibrary> {
        match self.slot.wait() {
            Ok(library) => library,
            Err(message) => panic!("the font library build panicked: {message}"),
        }
    }

    /// The library if it is built, without blocking. `None` while it is
    /// being built, and for good when the build panicked
    /// ([`Self::wait`] says why).
    #[must_use]
    pub fn try_get(&self) -> Option<&Arc<FontLibrary>> {
        self.slot.get().and_then(|built| built.as_ref().ok())
    }
}

impl std::fmt::Debug for PendingLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingLibrary")
            .field("built", &self.slot.get().is_some())
            .finish()
    }
}

/// A panic payload's message.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> Box<str> {
    payload
        .downcast_ref::<&str>()
        .map(|message| Box::from(*message))
        .or_else(|| {
            payload
                .downcast_ref::<String>()
                .map(|message| Box::from(message.as_str()))
        })
        .unwrap_or_else(|| Box::from("a panic with no message"))
}

/// Drop every host face whose families are not kept: the fallback list,
/// the symbol families, the app's families, the default family, and the
/// families the sans-serif and monospace generics name. KUI's styles name
/// a family or sans-serif; a serif, cursive or fantasy family's faces would
/// ride every scan for nothing. No shape asks for monospace any more:
/// upstream cosmic-text's Basic shaping fell back to it, and KUI's copy
/// walks the run's own fallback list instead (F-713, in
/// `vendor/cosmic-text/KUI-PATCH.md`). Its family stays kept, which costs
/// nothing: the generic names "Noto Sans Mono", which a Mac does not ship,
/// or with a default family set, that family, kept anyway; and a style that
/// names the monospace generic would need it. Removing a face keeps every
/// other face's id. Off macOS, with no fallback list, nothing is dropped.
fn curate(db: &mut fontdb::Database, app_families: &[String], default_family: Option<&str>) {
    curate_keeping(
        db,
        &[CURATED_FALLBACK_FAMILIES, CURATED_SYMBOL_FAMILIES],
        app_families,
        default_family,
    );
}

/// [`curate`], keeping the families of `lists` in place of the fallback
/// list and the symbol families.
fn curate_keeping(
    db: &mut fontdb::Database,
    lists: &[&[&str]],
    app_families: &[String],
    default_family: Option<&str>,
) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let generic = [fontdb::Family::SansSerif, fontdb::Family::Monospace];
    let mut kept: Vec<String> = lists
        .iter()
        .flat_map(|list| list.iter())
        .map(|family| (*family).to_owned())
        .chain(app_families.iter().cloned())
        .chain(default_family.map(str::to_owned))
        .chain(
            generic
                .iter()
                .map(|family| db.family_name(family).to_owned()),
        )
        .collect();
    kept.sort_unstable();
    kept.dedup();
    let dropped: Vec<fontdb::ID> = db
        .faces()
        .filter(|face| {
            !face
                .families
                .iter()
                .any(|(name, _)| kept.iter().any(|family| family.eq_ignore_ascii_case(name)))
        })
        .map(|face| face.id)
        .collect();
    for id in dropped {
        db.remove_face(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{TUFFY, bundled, tuffy};

    /// Font data whose bytes are held back until a gate opens: the build
    /// that reads it blocks there.
    struct Gated {
        bytes: &'static [u8],
        gate: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }

    impl AsRef<[u8]> for Gated {
        fn as_ref(&self) -> &[u8] {
            let (open, opened) = &*self.gate;
            let mut open = open.lock().expect("gate");
            while !*open {
                open = opened.wait(open).expect("gate");
            }
            self.bytes
        }
    }

    /// Font data that panics when read.
    struct Exploding;

    impl AsRef<[u8]> for Exploding {
        fn as_ref(&self) -> &[u8] {
            panic!("no font here")
        }
    }

    #[test]
    fn fonts_load_off_the_calling_thread() {
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        // A spawn that built on the caller would block until this thread
        // opens the gate, so the test reads which came first. It assumes a
        // spawn that does not build returns within the 300 ms sleep.
        let gatekeeper = {
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                *gate.0.lock().expect("gate") = true;
                gate.1.notify_all();
                Instant::now()
            })
        };
        let pending = bundled()
            .font_data(Gated {
                bytes: TUFFY,
                gate: Arc::clone(&gate),
            })
            .default_family("Tuffy")
            .spawn();
        let returned = Instant::now();
        assert!(pending.try_get().is_none(), "the build waits on the gate");
        let opened = gatekeeper.join().expect("gatekeeper");
        assert!(
            returned < opened,
            "spawn returned before the build could end"
        );
        let library = pending.wait();
        let build = library.build_info();
        assert_eq!(build.thread_name.as_deref(), Some(FONTS_THREAD));
        assert_eq!((build.system_fonts, build.faces), (SystemFonts::None, 1));
        assert!(build.elapsed > Duration::ZERO);
        let window = pending.clone();
        assert!(
            Arc::ptr_eq(window.wait(), library),
            "every window takes the one library"
        );
        // Control: `build` runs on the caller.
        let here = tuffy();
        assert_eq!(
            here.build_info().thread_name.as_deref(),
            std::thread::current().name()
        );
    }

    #[test]
    fn the_fonts_thread_runs_at_user_initiated_qos() {
        let library = bundled()
            .font_data(TUFFY)
            .default_family("Tuffy")
            .spawn()
            .wait()
            .clone();
        assert_eq!(
            library.build_info().user_initiated,
            cfg!(target_os = "macos"),
            "the first frame waits on this thread"
        );
        // Control: a thread that sets no class does not read as one.
        let plain = std::thread::spawn(tuffy).join().expect("plain build");
        assert!(!plain.build_info().user_initiated);
    }

    #[test]
    fn a_panicked_build_reaches_every_waiter() {
        let pending = bundled().font_data(Exploding).spawn();
        let window = pending.clone();
        let waited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = pending.wait();
        }));
        let payload = waited.expect_err("the waiter panics");
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .unwrap_or_default();
        assert!(
            message.contains("font library build panicked: no font here"),
            "{message}"
        );
        assert!(window.try_get().is_none(), "no library, for good");
    }

    /// Whether a face in `library` carries `family`, as cosmic's
    /// fallback finds it: by exact name.
    #[cfg(target_os = "macos")]
    fn installed(library: &FontLibrary, family: &str) -> bool {
        library
            .db
            .faces()
            .any(|face| face.families.iter().any(|(name, _)| name == family))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn curated_library_keeps_the_fallback_list() {
        let all = FontLibrary::builder()
            .system_fonts(SystemFonts::All)
            .build();
        let curated = FontLibrary::builder()
            .system_fonts(SystemFonts::Curated)
            .build();
        let installed_fallbacks: Vec<_> = CURATED_FALLBACK_FAMILIES
            .iter()
            .filter(|family| installed(&all, family))
            .collect();
        assert!(
            installed_fallbacks.len() > 20,
            "the host has most of the list: {installed_fallbacks:?}"
        );
        for family in &installed_fallbacks {
            assert!(installed(&curated, family), "{family} was dropped");
        }
        let build = curated.build_info();
        assert_eq!(build.system_faces, all.face_count());
        assert_eq!(build.faces, curated.face_count());
        assert!(curated.face_count() < all.face_count() / 2, "{build:?}");
        // Control: an installed family on no list is dropped, unless the
        // app names it.
        let other = all
            .db
            .faces()
            .flat_map(|face| face.families.iter().map(|(name, _)| name.clone()))
            .find(|name| !installed(&curated, name))
            .expect("a family curation drops");
        let named = FontLibrary::builder()
            .system_fonts(SystemFonts::Curated)
            .app_family(&other)
            .build();
        assert!(installed(&named, &other), "{other}");
        assert!(named.face_count() > curated.face_count());
    }

    /// Symbols the curated set drew as missing glyphs before it kept
    /// Apple Symbols: cosmic-text's fallback list has no face for them. If
    /// a macOS update gives a fallback-list font these glyphs, the control
    /// in the test below fails: the symbol families are then no longer
    /// needed for them.
    #[cfg(target_os = "macos")]
    const LOST_SYMBOLS: &str = "\u{27F3}\u{27F6}";

    /// The family of the face each glyph of `text` shaped to in `library`'s
    /// default style, or `None` for a missing glyph.
    #[cfg(target_os = "macos")]
    fn symbol_faces(library: &FontLibrary, text: &str) -> Vec<Option<String>> {
        let mut engine = crate::TextEngine::new(library);
        let (table, _) = library.face_table();
        let shaped = Arc::clone(engine.shape_style(text, &crate::TextStyle::default(), None, 1.0));
        shaped
            .glyph_runs
            .iter()
            .flat_map(crate::GlyphRun::located)
            .map(|(key, _)| {
                (key.glyph_id() != 0).then(|| {
                    table
                        .id_of(key.face_index())
                        .and_then(|id| library.db.face(id))
                        .and_then(|face| face.families.first())
                        .map(|(name, _)| name.clone())
                        .unwrap_or_default()
                })
            })
            .collect()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn curated_library_draws_the_symbols_the_fallback_list_lacks() {
        let curated = FontLibrary::builder().build();
        let symbols = symbol_faces(&curated, LOST_SYMBOLS);
        assert_eq!(
            symbols,
            vec![Some("Apple Symbols".to_owned()); 2],
            "each symbol draws from Apple Symbols"
        );
        // Control: curated to the fallback list alone, both are missing.
        let all = FontLibrary::builder()
            .system_fonts(SystemFonts::All)
            .build();
        let mut db = all.db.clone();
        curate_keeping(&mut db, &[CURATED_FALLBACK_FAMILIES], &[], None);
        let fallback_only =
            FontLibrary::from_parts(db, "en-US".to_owned(), all.build_info().clone(), &[]);
        assert!(fallback_only.face_count() < curated.face_count());
        assert_eq!(symbol_faces(&fallback_only, LOST_SYMBOLS), vec![None, None]);
    }

    /// `CURATED_FALLBACK_FAMILIES` is cosmic-text's macOS fallback list:
    /// the common list and every script's list for every locale it
    /// distinguishes, less the forbidden families.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_curated_list_is_cosmics_fallback_list() {
        use cosmic_text::{Fallback, PlatformFallback};
        use unicode_script::UnicodeScript;
        let scripts: std::collections::HashSet<_> = (0..=u32::from(char::MAX))
            .filter_map(char::from_u32)
            .map(|character| character.script())
            .collect();
        assert!(scripts.len() > 150, "every script has a character");
        let fallback = PlatformFallback;
        let mut cosmic: Vec<&str> = fallback.common_fallback().to_vec();
        for locale in ["en-US", "ja", "ko", "zh-HK", "zh-TW"] {
            for script in &scripts {
                cosmic.extend(fallback.script_fallback(*script, locale));
            }
        }
        cosmic.retain(|family| !fallback.forbidden_fallback().contains(family));
        cosmic.sort_unstable();
        cosmic.dedup();
        let mut ours = CURATED_FALLBACK_FAMILIES.to_vec();
        ours.sort_unstable();
        ours.dedup();
        assert_eq!(ours.len(), CURATED_FALLBACK_FAMILIES.len(), "no repeats");
        assert_eq!(ours, cosmic);
    }
}
