//! The chart catalog ([`CATALOG`]): kui-chart's node kinds and its one
//! part, the hover readout's card ([`READOUT`]).
//!
//! A window that draws charts registers the catalog (the `kui` facade does
//! when its `chart` feature is on; a window built by hand passes it to
//! `Theme::install_with`). The card falls back to the tooltip's look, so a
//! feel styles it only if it wants it to differ.

use kui_core::node::CatalogId;
use kui_widgets::catalog::{PartId, PartSpec, room};
use kui_widgets::{Catalog, Part};

use crate::kinds;

/// The catalog's part specs, by local index.
static PARTS: [PartSpec; 1] = [PartSpec::new(4, &room::COMPACT)
    .falls_back_to(Part::TOOLTIP.id())
    .named("READOUT", PartId::of(CatalogId::CHART, 0))];

/// kui-chart's catalog: its node kinds and the readout's card.
pub static CATALOG: Catalog = Catalog::new(CatalogId::CHART, "chart", kinds::NAMES, &PARTS);

/// The hover readout's card: the tooltip's look unless a feel gives it its
/// own.
pub const READOUT: Part = CATALOG.at(0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_falls_back_to_the_tooltip() {
        assert_eq!(READOUT.fallback(), Some(Part::TOOLTIP));
        assert_eq!(CATALOG.id(), CatalogId::CHART);
        assert_eq!(CATALOG.kinds(), kinds::NAMES);
    }
}
