//! CNC Trough's icons: Phosphor's, in the regular stroke, and in the bold one
//! where it would be thinner than a pixel.
//!
//! It links Phosphor's Regular and Bold faces (kui-icons' `regular` and
//! `bold` features, 68,208 and 67,372 bytes), not Fill (59,568). Cargo
//! unifies features over a build, so the saving shows only in an app that
//! links this theme alone: a build that also links another theme, or a
//! workspace build, links every weight any of its crates names, and so
//! does an app that depends on kui-icons itself with its default features
//! (it should turn them off: kui-icons' Weights).

use kui_icons as icons;
use kui_icons::PHOSPHOR;
use kui_types::icon::{IconWeight, IconWeights};
use kui_widgets::{Glyph, GlyphRoles};

/// The icon of each of the controls' marks.
pub static TROUGH_GLYPHS: GlyphRoles = GlyphRoles::new(
    &[&PHOSPHOR],
    IconWeights {
        regular: IconWeight::Regular,
        small: IconWeight::Bold,
    },
    [
        (Glyph::Disclosure, icons::CARET_RIGHT),
        (Glyph::DisclosureOpen, icons::CARET_DOWN),
        (Glyph::Selector, icons::CARET_UP_DOWN),
        (Glyph::Back, icons::CARET_LEFT),
        (Glyph::Forward, icons::CARET_RIGHT),
        (Glyph::Close, icons::X),
        (Glyph::Check, icons::CHECK),
        (Glyph::Mixed, icons::MINUS),
        (Glyph::Search, icons::MAGNIFYING_GLASS),
        (Glyph::Clear, icons::X_CIRCLE),
        (Glyph::Add, icons::PLUS),
        (Glyph::Remove, icons::MINUS),
        (Glyph::More, icons::DOTS_THREE),
        (Glyph::Info, icons::INFO),
        (Glyph::Warning, icons::WARNING),
        (Glyph::Error, icons::WARNING_OCTAGON),
        (Glyph::Success, icons::CHECK_CIRCLE),
        (Glyph::SortUp, icons::CARET_UP),
        (Glyph::SortDown, icons::CARET_DOWN),
        (Glyph::Menu, icons::LIST),
        (Glyph::Drag, icons::DOTS_SIX_VERTICAL),
    ],
);

#[cfg(test)]
mod tests {
    use super::*;

    /// A pop-up's mark is the up and down carets, not the menu's one caret.
    #[test]
    fn the_selector_is_the_up_and_down_carets() {
        assert_eq!(TROUGH_GLYPHS.icon(Glyph::Selector), icons::CARET_UP_DOWN);
        assert_ne!(
            TROUGH_GLYPHS.icon(Glyph::Selector),
            TROUGH_GLYPHS.icon(Glyph::DisclosureOpen)
        );
    }

    /// Every weight the feel names is linked, and the manifest names those
    /// weights' features and no other: Cargo unifies features over a build,
    /// so the faces linked in a test build can be more than this crate's
    /// own, and only its manifest says what an app linking it alone carries.
    #[test]
    fn it_links_the_icon_weights_it_names_and_no_other() {
        let IconWeights { regular, small } = TROUGH_GLYPHS.weights();
        for weight in [regular, small] {
            assert!(PHOSPHOR.face(weight).is_some(), "{weight:?} is not linked");
        }
        let named: Vec<&str> = [
            (IconWeight::Regular, "regular"),
            (IconWeight::Bold, "bold"),
            (IconWeight::Fill, "fill"),
        ]
        .into_iter()
        .filter(|&(weight, _)| weight == regular || weight == small)
        .map(|(_, feature)| feature)
        .collect();
        let features = named
            .iter()
            .map(|feature| format!("\"{feature}\""))
            .collect::<Vec<_>>();
        let line = format!(
            "kui-icons = {{ workspace = true, features = [{}] }}",
            features.join(", ")
        );
        let manifest = include_str!("../Cargo.toml");
        assert_eq!(
            manifest
                .lines()
                .filter(|l| l.starts_with("kui-icons"))
                .collect::<Vec<_>>(),
            [line.as_str()],
            "the manifest's kui-icons line names other weights than the feel's"
        );
    }
}
