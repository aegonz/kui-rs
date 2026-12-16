//! CNC Trough's icons: Phosphor's, in the regular stroke, and in the bold one
//! where it would be thinner than a pixel.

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
}
