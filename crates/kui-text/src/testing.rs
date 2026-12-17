//! Deterministic text for other crates' tests (`testing`): the bundled IBM
//! Plex Sans face (SIL Open Font License, `fonts/IBMPlexSans-LICENSE.txt`)
//! and a library of it alone.
//!
//! [`TEST_ICONS`] is a small icon set of KUI's own; [`plex_sans_with`]
//! adds icon sets to the library.
//!
//! A library from [`plex_sans`] loads no host font
//! ([`SystemFonts::None`]), so text shapes the same on every machine. The
//! face has `GDEF`, `GPOS` and `GSUB` tables and no `morx` or `kern`, so
//! it shapes on the same path as the faces an app bundles. Its digits are
//! tabular: 600 of 1,000 units each. [`plex_sans_over_host`] adds the
//! host's curated fonts, for the rows that measure the fallback walk; it
//! is not the same on every machine.

use std::sync::{Arc, Barrier};

use kui_types::catalog::CatalogId;
use kui_types::icon::IconSet;

use crate::{FontLibrary, SystemFonts};

/// IBM Plex Sans Regular, the face's bytes.
pub const PLEX_SANS: &[u8] = include_bytes!("../fonts/IBMPlexSans-Regular.ttf");

/// The face's family name.
pub const PLEX_SANS_FAMILY: &str = "IBM Plex Sans";

/// An icon set of four simple shapes in the Regular weight alone, for
/// tests that need a set of known boxes or one other than an app's.
///
/// In order: a square inside the em, a triangle whose corners fall between
/// pixels, a square that reaches past the em on every side, and an icon
/// with no ink. Its em is 1,024 units, 960 above the baseline. The face is
/// written by this crate's test font writer (`tests/support/otf.rs`).
pub static TEST_ICONS: IconSet = IconSet {
    id: CatalogId::TEST,
    name: "KUI test icons",
    faces: [
        Some(include_bytes!("../fonts/KuiTestIcons.ttf")),
        None,
        None,
    ],
    codes: &[0xE000, 0xE001, 0xE002, 0xE003],
    licence: "Test data of KUI's own, under KUI's licence.",
};

/// A library of IBM Plex Sans alone, its default family, with no host
/// font. Building one parses the face; a test process builds one and
/// shares it.
#[must_use]
pub fn plex_sans() -> FontLibrary {
    plex_sans_with(&[])
}

/// [`plex_sans`] with icon sets `sets`.
///
/// A test window whose feel draws glyph roles passes the sets they draw
/// from (`GlyphRoles::sets` in kui-widgets), as an app's fonts hold them.
#[must_use]
pub fn plex_sans_with(sets: &[&'static IconSet]) -> FontLibrary {
    FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(PLEX_SANS)
        .default_family(PLEX_SANS_FAMILY)
        .icon_sets(sets)
        .build()
}

/// [`plex_sans`] over the curated host fonts ([`SystemFonts::Curated`]).
///
/// A character Plex lacks walks the host's fallback faces. Unlike
/// [`plex_sans`], what it draws and what the walk costs depend on the
/// machine's fonts.
#[must_use]
pub fn plex_sans_over_host() -> FontLibrary {
    FontLibrary::builder()
        .system_fonts(SystemFonts::Curated)
        .font_data(PLEX_SANS)
        .default_family(PLEX_SANS_FAMILY)
        .build()
}

/// Hold `library`'s background numeric proof worker before its next publication.
///
/// When `barrier` is `Some`, the worker waits on it before publishing; pass
/// `None` to release subsequent publications. For deterministic pre/post-landing
/// tests across downstream crates.
pub fn hold_numeric_proof(library: &FontLibrary, barrier: Option<Arc<Barrier>>) {
    library.numeric_store().hold(barrier);
}

/// Poll `ready` until it yields `Some`, in a test that waits on `library`'s
/// background numeric proof worker (a table landing, or the window wake a
/// publication sends).
///
/// It counts active 2 ms ticks, so a `SIGSTOP` quiet fence never trips it,
/// and starts the proof budget (about 2 minutes) only once the worker has
/// begun proving, so a `QOS_CLASS_UTILITY` worker starved by build load
/// never fails a test by wall clock (F-419, batch 35). It panics at once,
/// with `what`, if the worker thread died before it began proving; a worker
/// that dies mid-proof is caught by the proof budget instead.
///
/// # Panics
///
/// When the worker died before proving, or did not publish within the
/// budget.
#[cfg(feature = "counters")]
pub fn wait_for_numeric_worker<T>(
    library: &FontLibrary,
    ready: impl FnMut() -> Option<T>,
    what: &str,
) -> T {
    crate::numeric::table::wait_for_worker(library, ready, what)
}
