//! The node kinds kui-chart mounts, in its own catalog
//! ([`CatalogId::CHART`]). The list is checked in const: no duplicate, and
//! every kind in the catalog and its declared locals. Only listed kinds are
//! checked: a kind packed by hand elsewhere is not.
//!
//! A chart mounts one node of each: the chart itself, its plot (a segment
//! root that draws the data), an axis node per axis, and the readout (an
//! overlay root that draws the hover display). The legend is ordinary
//! widgets.
//!
//! [`CatalogId::CHART`]: kui_core::node::CatalogId::CHART

use kui_core::node::CatalogId;

kui_types::kinds! {
    pub(crate) catalog CatalogId::CHART, locals 0..=0xFF;
    /// The chart: lays out its plot, axes and legend.
    CHART = 0;
    /// The plot: bars, gridlines, series and arcs.
    PLOT = 1;
    /// The x axis's labels.
    AXIS_X = 2;
    /// The y axis's labels.
    AXIS_Y = 3;
    /// The hover readout, in the overlay band.
    READOUT = 4;
    /// A legend entry's swatch.
    SWATCH = 5;
    /// A chart's legend: wraps its entries into rows within the chart's width.
    LEGEND = 6;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind is the chart catalog's, numbered as listed.
    #[test]
    fn the_kinds_are_the_chart_catalogs() {
        assert!(ALL.iter().all(|kind| kind.catalog() == CatalogId::CHART));
        assert_eq!(
            NAMES,
            &[
                (0, "CHART"),
                (1, "PLOT"),
                (2, "AXIS_X"),
                (3, "AXIS_Y"),
                (4, "READOUT"),
                (5, "SWATCH"),
                (6, "LEGEND"),
            ]
        );
        assert_eq!(
            [CHART, PLOT, AXIS_X, AXIS_Y, READOUT, SWATCH, LEGEND].map(|kind| kind.local()),
            [0, 1, 2, 3, 4, 5, 6]
        );
    }
}
