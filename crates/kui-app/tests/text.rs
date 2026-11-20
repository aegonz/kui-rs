//! The harness's font is the bundled IBM Plex Sans, alone: a changed face
//! changes a known advance, and this fails.

use kui_app::testing::font_library;
use kui_text::testing::PLEX_SANS_FAMILY;
use kui_text::{FamilyStatus, TextEngine, TextStyle};

/// Plex Sans's units per em (`head`).
const UNITS_PER_EM: f32 = 1000.0;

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
    assert_eq!(engine.family_status(style), FamilyStatus::Installed);
    for (text, units) in [("0", 600.0), ("H", 707.0), ("0123456789", 6000.0)] {
        let width = engine.shape(text, style, None, 1.0).width();
        assert_eq!(width, units, "{text:?} is {width} px at 1,000 px");
    }
}
