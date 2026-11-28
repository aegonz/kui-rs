//! The dashboard screen ([`kui_reference::desk`]) headless, through
//! `kui::testing`: a resize that moves a tile's box across a threshold
//! changes its tier in that step, and the tier is the one its box reaches.
//! The window proof (each view following its tier with no stale frame on
//! glass) is `cargo run -p kui-reference --example dashboard`.

use kui::core::node::NodeId;
use kui::dashboard::{Tier, TileFrameBody};
use kui::prelude::*;
use kui::testing::{Env, Harness, shared_font_library};
use kui_reference::app;
use kui_reference::desk::{Desk, DeskTiles};

/// The tile frames, in tree order, and their tiers.
fn tiers(harness: &Harness) -> Vec<Option<Tier>> {
    let phases = harness.core().phases();
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![harness.root()];
    while let Some(node) = stack.pop() {
        if let Some(frame) = harness.body::<TileFrameBody<DeskTiles>>(node) {
            out.push(frame.tier());
        }
        if let Some(kids) = nodes.children(node) {
            let kids: Vec<NodeId> = kids.iter().collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    out
}

/// At 1280 points the charts are wide, the quotes at their top tier and
/// the log in two columns; at 1000 the charts are compact and the quotes
/// a tier down; at 900 the log is in one column. Each change lands in the
/// step its resize does.
#[test]
fn the_desk_follows_its_tiers_as_the_window_resizes() {
    let app = app().fonts(shared_font_library());
    let env = Env::PANEL.with_viewport(Viewport {
        width: 1280,
        height: 800,
        scale: 1.0,
    });
    let mut harness = Harness::with_options(env, app.options(), |cx| app.setup(cx, Desk::new));
    harness.step();
    let t = |n| Some(Tier(n));
    // Draw order: chart, quote, quote, log, quote, chart.
    assert_eq!(tiers(&harness), [t(1), t(2), t(2), t(1), t(2), t(1)]);
    harness.resize_logical(1000.0, 800.0, 1.0);
    harness.step();
    assert_eq!(tiers(&harness), [t(0), t(1), t(1), t(1), t(1), t(0)]);
    harness.resize_logical(900.0, 800.0, 1.0);
    harness.step();
    assert_eq!(tiers(&harness), [t(0), t(1), t(1), t(0), t(1), t(0)]);
}
