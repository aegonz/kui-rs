//! The dashboard screen: a system monitor whose tile kinds switch tiers as
//! the window resizes.
//!
//! Each kind sits on a [`kui::dashboard`] snap grid and shows another view
//! when the window's width moves its box across a tier threshold. A CPU
//! chart is compact below 520 points wide and wide above (ADR-027's query),
//! the memory and network gauges have three tiers and clip their content,
//! and the event log scrolls and shows a second column above 300 points.
//! Each tier's view names its tier, so a stale frame (a box at one tier
//! showing another's view) shows on screen. `cargo run -p kui-reference
//! --example dashboard` opens it.

use kui::dashboard::{
    DashState, Dashboard, GridSpec, Overflow, Sizing, Tier, TierAxis, Tiers, TileAt, TileId,
    TileKind, Tiles,
};
use kui::prelude::*;

use crate::AppStyles;

/// A CPU chart: 6 by 3 cells, wide at 520 points.
pub const CPU: TileKind = TileKind(0);
/// A memory gauge: 3 by 2 cells, clipped, with tiers at 200 and 260 points.
pub const MEMORY: TileKind = TileKind(1);
/// An event log: 4 by 4 cells, scrolling, with two columns above 300 points.
pub const LOG: TileKind = TileKind(2);
/// A network gauge: sized as [`MEMORY`].
pub const NETWORK: TileKind = TileKind(3);

/// The tiles the screen opens with, by kind, in draw order.
pub const TILES: [TileKind; 6] = [CPU, MEMORY, NETWORK, LOG, MEMORY, CPU];

/// Each tile's header height, in points.
const HEADER: f32 = 28.0;

/// A CPU chart: 6 by 3, its wide view from 520 points (16 points of
/// hysteresis).
const CPU_SIZING: Sizing = Sizing::new(6, 3)
    .with_tiers(Tiers::points(TierAxis::Width, &[520.0], 16.0))
    .with_header(HEADER);

/// A gauge: 3 by 2, clipped, with views from 200 and 260 points (8 points
/// of hysteresis).
const GAUGE_SIZING: Sizing = Sizing::new(3, 2)
    .with_overflow(Overflow::Clip)
    .with_tiers(Tiers::points(TierAxis::Width, &[200.0, 260.0], 8.0))
    .with_header(HEADER);

/// An event log: 4 by 4, scrolling, with a second view from 300 points.
const LOG_SIZING: Sizing = Sizing::new(4, 4)
    .with_overflow(Overflow::Scroll(ScrollAxes::Vertical))
    .with_tiers(Tiers::points(TierAxis::Width, &[300.0], 0.0))
    .with_header(HEADER);

/// The event log's lines.
const LINES: [&str; 24] = [
    "09:30:00 boot",
    "09:30:02 disk mounted",
    "09:30:05 sync",
    "09:30:09 backup 200 MB",
    "09:30:14 retry",
    "09:30:20 sync",
    "09:30:27 backup 50 MB",
    "09:30:35 sync",
    "09:30:44 backup 300 MB",
    "09:30:54 retry",
    "09:31:05 sync",
    "09:31:17 backup 100 MB",
    "09:31:30 sync",
    "09:31:44 backup 75 MB",
    "09:31:59 retry",
    "09:32:15 sync",
    "09:32:32 backup 125 MB",
    "09:32:50 sync",
    "09:33:09 backup 60 MB",
    "09:33:29 retry",
    "09:33:50 sync",
    "09:34:12 backup 90 MB",
    "09:34:35 sync",
    "09:34:59 idle",
];

/// A gauge's rows, top first: its third row shows from tier 2, its
/// second from tier 1.
const fn gauge_rows(kind: TileKind) -> [&'static str; 3] {
    if kind.0 == NETWORK.0 {
        ["In 48.2 Mb/s", "Out 6.1 Mb/s", "Errors 0"]
    } else {
        ["Used 11.8 GB", "Free 4.2 GB", "Swap 0.6 GB"]
    }
}

/// The screen's tiles: their kinds' sizing, and a view a tier at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorTiles {
    styles: AppStyles,
}

impl MonitorTiles {
    /// The tiles, in [`AppStyles::IDS`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            styles: AppStyles::IDS,
        }
    }
}

impl Default for MonitorTiles {
    fn default() -> Self {
        Self::new()
    }
}

impl Tiles for MonitorTiles {
    fn sizing(&self, kind: TileKind) -> Option<Sizing> {
        match kind {
            CPU => Some(CPU_SIZING),
            MEMORY | NETWORK => Some(GAUGE_SIZING),
            LOG => Some(LOG_SIZING),
            _ => None,
        }
    }

    fn header(&self, at: TileAt, ui: &mut Ui<'_>) {
        let title = match at.kind {
            CPU => "CPU",
            MEMORY => "Memory",
            NETWORK => "Network",
            _ => "Events",
        };
        ui.padding(EdgeInsets::symmetric(10.0, 6.0)).show(|ui| {
            ui.add(Label::text(title, self.styles.caption));
        });
    }

    fn view(&self, at: TileAt, ui: &mut Ui<'_>) {
        let styles = self.styles;
        ui.padding(EdgeInsets::all(10.0))
            .show(|ui| match (at.kind, at.tier) {
                (CPU, Tier(0)) => {
                    ui.column().gap(6.0).stretch().show(|ui| {
                        ui.add(Label::text("Compact CPU (tier 0)", styles.value));
                        ui.add(Label::text("Load 41.3 %", styles.body));
                    });
                }
                (CPU, _) => {
                    ui.row().gap(16.0).show(|ui| {
                        ui.column().gap(6.0).stretch().show(|ui| {
                            ui.add(Label::text("Wide CPU (tier 1)", styles.value));
                            ui.add(Label::text("Load 41.3 %", styles.body));
                        });
                        ui.column().gap(6.0).stretch().show(|ui| {
                            ui.add(Label::text("Peak 72.4 %", styles.body));
                            ui.add(Label::text("Idle 58.7 %", styles.body));
                        });
                    });
                }
                (MEMORY | NETWORK, Tier(tier)) => {
                    let [first, second, third] = gauge_rows(at.kind);
                    ui.column().gap(6.0).stretch().show(|ui| {
                        ui.add(Label::text(
                            ["Gauge (tier 0)", "Gauge (tier 1)", "Gauge (tier 2)"]
                                [usize::from(tier.min(2))],
                            styles.value,
                        ));
                        ui.add(Label::text(first, styles.body));
                        if tier >= 1 {
                            ui.add(Label::text(second, styles.body));
                        }
                        if tier >= 2 {
                            ui.add(Label::text(third, styles.body));
                        }
                    });
                }
                (_, Tier(tier)) => {
                    let name = if tier == 0 {
                        "Events (tier 0)"
                    } else {
                        "Events (tier 1)"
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
pub struct Monitor(Dashboard<MonitorTiles>);

impl Monitor {
    /// Make the screen's dashboard and add [`TILES`] to it, each where it
    /// first fits.
    ///
    /// # Panics
    ///
    /// Never: the default capacity holds [`TILES`], each of a known kind.
    #[must_use]
    pub fn new(cx: &mut Setup<'_, '_>) -> Self {
        let tiles = MonitorTiles::new();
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
    pub const fn dashboard(&self) -> Dashboard<MonitorTiles> {
        self.0
    }
}

impl Component for Monitor {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(self.0);
    }
}
