//! The harness's font is the bundled IBM Plex Sans, alone: a changed face
//! changes its bytes or a known advance, a host font in the library
//! changes a family's status, and this fails.

use kui_app::testing::font_library;
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY};
use kui_text::{FamilyStatus, TextEngine, TextStyle};

/// Plex Sans's units per em (`head`).
const UNITS_PER_EM: f32 = 1000.0;

/// The face file's length and its 64-bit FNV-1a hash.
const FACE: (usize, u64) = (200_500, 0x3f41_63ae_05c5_29ff);

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[test]
fn the_bundled_face_is_the_pinned_file() {
    assert_eq!((PLEX_SANS.len(), fnv1a(PLEX_SANS)), FACE);
}

/// Its advances (`hmtx`), in font units: each digit 600 (tabular), `H`
/// 707. At a size of one pixel per unit they are whole pixels, which the
/// shaped width (rounded up to a whole pixel) shows exactly.
#[test]
fn the_bundled_face_has_its_known_advances() {
    let mut engine = TextEngine::new(font_library());
    let style = engine.style(
        &TextStyle::default()
            .font_family(PLEX_SANS_FAMILY)
            .font_size(UNITS_PER_EM),
    );
    assert_eq!(engine.family_status(style), Some(FamilyStatus::Installed));
    for (text, units) in [("0", 600.0), ("H", 707.0), ("0123456789", 6000.0)] {
        let width = engine
            .shape(text, style, None, 1.0)
            .expect("a registered style")
            .width();
        assert_eq!(width, units, "{text:?} is {width} px at 1,000 px");
    }
}

/// No host font: a family every Mac has is missing from the library.
#[test]
fn the_library_holds_no_host_font() {
    let mut engine = TextEngine::new(font_library());
    let style = engine.style(&TextStyle::default().font_family("Helvetica"));
    assert_eq!(engine.family_status(style), Some(FamilyStatus::Missing));
}
