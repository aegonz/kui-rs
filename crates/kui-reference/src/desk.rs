//! The dashboard screen: three tile kinds that switch tiers as the window
//! resizes.
//!
//! Each kind sits on a [`kui::dashboard`] snap grid and shows another view
//! when the window's width moves its box across a tier threshold. A chart is
//! compact below 520 points wide and wide above (ADR-027's query), a
//! quote has three tiers and clips its content, and a log scrolls and
//! shows a second column above 300 points. Each tier's view names its
//! tier, so a stale frame (a box at one tier showing another's view)
//! shows on screen. `cargo run -p kui-reference --example dashboard`
//! opens it.

use kui::dashboard::{
    DashState, Dashboard, GridSpec, Overflow, Sizing, Tier, TierAxis, Tiers, TileAt, TileId,
    TileKind, Tiles,
};
use kui::prelude::*;

use crate::AppStyles;

/// A chart: 6 by 3 cells, wide at 520 points.
pub const CHART: TileKind = TileKind(0);
/// A quote: 3 by 2 cells, clipped, with tiers at 200 and 260 points.
pub const QUOTE: TileKind = TileKind(1);
/// A log: 4 by 4 cells, scrolling, with two columns above 300 points.
pub const LOG: TileKind = TileKind(2);

/// The tiles the screen opens with, by kind, in draw order.
pub const TILES: [TileKind; 6] = [CHART, QUOTE, QUOTE, LOG, QUOTE, CHART];

/// Each tile's header height, in points.
const HEADER: f32 = 28.0;

/// A chart: 6 by 3, its wide view from 520 points (16 points of
/// hysteresis).
const CHART_SIZING: Sizing = Sizing::new(6, 3)
    .with_tiers(Tiers::points(TierAxis::Width, &[520.0], 16.0))
    .with_header(HEADER);

/// A quote: 3 by 2, clipped, with views from 200 and 260 points (8 points
/// of hysteresis).
const QUOTE_SIZING: Sizing = Sizing::new(3, 2)
    .with_overflow(Overflow::Clip)
    .with_tiers(Tiers::points(TierAxis::Width, &[200.0, 260.0], 8.0))
    .with_header(HEADER);

/// A log: 4 by 4, scrolling, with a second view from 300 points.
const LOG_SIZING: Sizing = Sizing::new(4, 4)
    .with_overflow(Overflow::Scroll(ScrollAxes::Vertical))
    .with_tiers(Tiers::points(TierAxis::Width, &[300.0], 0.0))
    .with_header(HEADER);

/// The log's lines.
const LINES: [&str; 24] = [
    "09:30:00 open",
    "09:30:02 fill 100",
    "09:30:05 quote",
    "09:30:09 fill 200",
    "09:30:14 cancel",
    "09:30:20 quote",
    "09:30:27 fill 50",
    "09:30:35 quote",
    "09:30:44 fill 300",
    "09:30:54 cancel",
    "09:31:05 quote",
    "09:31:17 fill 100",
    "09:31:30 quote",
    "09:31:44 fill 75",
    "09:31:59 cancel",
    "09:32:15 quote",
    "09:32:32 fill 125",
    "09:32:50 quote",
    "09:33:09 fill 60",
    "09:33:29 cancel",
    "09:33:50 quote",
    "09:34:12 fill 90",
    "09:34:35 quote",
    "09:34:59 close",
];

/// The screen's tiles: their kinds' sizing, and a view a tier at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeskTiles {
    styles: AppStyles,
}

impl DeskTiles {
    /// The tiles, in [`AppStyles::IDS`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            styles: AppStyles::IDS,
        }
    }
}

impl Default for DeskTiles {
    fn default() -> Self {
        Self::new()
    }
}

impl Tiles for DeskTiles {
    fn sizing(&self, kind: TileKind) -> Option<Sizing> {
        match kind {
            CHART => Some(CHART_SIZING),
            QUOTE => Some(QUOTE_SIZING),
            LOG => Some(LOG_SIZING),
            _ => None,
        }
    }

    fn header(&self, at: TileAt, ui: &mut Ui<'_>) {
        let title = match at.kind {
            CHART => "Chart",
            QUOTE => "Quote",
            _ => "Log",
        };
        ui.padding(EdgeInsets::symmetric(10.0, 6.0)).show(|ui| {
            ui.add(Label::text(title, self.styles.caption));
        });
    }

    fn view(&self, at: TileAt, ui: &mut Ui<'_>) {
        let styles = self.styles;
        ui.padding(EdgeInsets::all(10.0))
            .show(|ui| match (at.kind, at.tier) {
                (CHART, Tier(0)) => {
                    ui.column().gap(6.0).stretch().show(|ui| {
                        ui.add(Label::text("Compact chart (tier 0)", styles.value));
                        ui.add(Label::text("Last 412.30", styles.body));
                    });
                }
                (CHART, _) => {
                    ui.row().gap(16.0).show(|ui| {
                        ui.column().gap(6.0).stretch().show(|ui| {
                            ui.add(Label::text("Wide chart (tier 1)", styles.value));
                            ui.add(Label::text("Last 412.30", styles.body));
                        });
                        ui.column().gap(6.0).stretch().show(|ui| {
                            ui.add(Label::text("High 415.10", styles.body));
                            ui.add(Label::text("Low 409.85", styles.body));
                        });
                    });
                }
                (QUOTE, Tier(tier)) => {
                    ui.column().gap(6.0).stretch().show(|ui| {
                        ui.add(Label::text(
                            ["Quote (tier 0)", "Quote (tier 1)", "Quote (tier 2)"]
                                [usize::from(tier.min(2))],
                            styles.value,
                        ));
                        ui.add(Label::text("Bid 412.28", styles.body));
                        if tier >= 1 {
                            ui.add(Label::text("Ask 412.32", styles.body));
                        }
                        if tier >= 2 {
                            ui.add(Label::text("Spread 0.04", styles.body));
                        }
                    });
                }
                (_, Tier(tier)) => {
                    let name = if tier == 0 {
                        "Log (tier 0)"
                    } else {
                        "Log (tier 1)"
                    };
                    ui.column().gap(6.0).stretch().show(|ui| {
                        ui.add(Label::text(name, styles.value));
                        for (key, line) in (0..).zip(LINES) {
                            if tier == 0 {
                                ui.add(Label::text(line, styles.body).key(key));
                            } else {
                                ui.row().gap(12.0).key(key).show(|ui| {
                                    ui.add(Label::text(line, styles.body));
                                    ui.add(Label::text("ok", styles.caption));
                                });
                            }
                        }
                    });
                }
            });
    }
}

/// The dashboard screen, [`Self::new`] its root: the tiles of [`TILES`]
/// on the default grid, in a page that scrolls.
#[derive(Clone, Copy, PartialEq)]
pub struct Desk(Dashboard<DeskTiles>);

impl Desk {
    /// Make the screen's dashboard and add [`TILES`] to it, each where it
    /// first fits.
    ///
    /// # Panics
    ///
    /// Never: the default capacity holds [`TILES`], each of a known kind.
    #[must_use]
    pub fn new(cx: &mut Setup<'_, '_>) -> Self {
        let tiles = DeskTiles::new();
        let lease = cx.lease();
        let state = DashState::new(lease, GridSpec::DEFAULT);
        let page = lease.insert_state(ScrollState::new);
        for (n, kind) in (1..).zip(TILES) {
            let id = TileId::new(n).expect("from 1");
            DashState::add(lease, state, &tiles, id, kind, None).expect("room");
        }
        Self(Dashboard { state, page, tiles })
    }

    /// The screen's dashboard.
    #[must_use]
    pub const fn dashboard(&self) -> Dashboard<DeskTiles> {
        self.0
    }
}

impl Component for Desk {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(self.0);
    }
}
