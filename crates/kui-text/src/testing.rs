//! Deterministic text for other crates' tests (`testing`): the bundled IBM
//! Plex Sans face (SIL Open Font License, `fonts/IBMPlexSans-LICENSE.txt`)
//! and a library of it alone.
//!
//! A library from [`plex_sans`] loads no host font
//! ([`SystemFonts::None`]), so text shapes the same on every machine. The
//! face has `GDEF`, `GPOS` and `GSUB` tables and no `morx` or `kern`, so
//! it shapes on the same path as the faces an app bundles. Its digits are
//! tabular: 600 of 1,000 units each.

use std::sync::{Arc, Barrier};

use crate::{FontLibrary, SystemFonts};

/// IBM Plex Sans Regular, the face's bytes.
pub const PLEX_SANS: &[u8] = include_bytes!("../fonts/IBMPlexSans-Regular.ttf");

/// The face's family name.
pub const PLEX_SANS_FAMILY: &str = "IBM Plex Sans";

/// A library of IBM Plex Sans alone, its default family, with no host
/// font. Building one parses the face; a test process builds one and
/// shares it.
#[must_use]
pub fn plex_sans() -> FontLibrary {
    FontLibrary::builder()
        .system_fonts(SystemFonts::None)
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
