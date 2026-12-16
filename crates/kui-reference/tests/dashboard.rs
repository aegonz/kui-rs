//! The dashboard screen ([`kui_reference::monitor`]) headless, through
//! `kui::testing`: a resize that moves a tile's box across a threshold
//! changes its tier in the one frame of that step, down and back up; a
//! tile held by its hysteresis keeps its view where a fresh window shows
//! the other; and each content is the one its tier names. The window proof
//! (each view following its tier with no stale frame on glass) is
//! `cargo run -p kui-reference --example dashboard`.

use std::collections::HashMap;

use kui::core::node::NodeId;
use kui::dashboard::{Tier, TileFrameBody, TileKind};
use kui::prelude::*;
use kui::testing::{Env, Harness, fonts_for};
use kui_reference::app;
use kui_reference::monitor::{Monitor, MonitorTiles, TILES};

/// The monitor in a window `width` points wide, after its first step.
fn monitor(width: u32) -> Harness {
    let app = app();
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let env = Env::PANEL.with_viewport(Viewport {
        width,
        height: 800,
        scale: 1.0,
    });
    let mut harness = Harness::with_options(env, app.options(), |cx| app.setup(cx, Monitor::new));
    harness.step();
    harness
}

/// The tile frames, in tree order: each one's tier and the nodes under
/// it. A content left at another tier than its frame's has another count.
fn frames(harness: &Harness) -> Vec<(Option<Tier>, usize)> {
    let phases = harness.core().phases();
    let nodes = phases.nodes();
    let below = |node: NodeId| {
        let mut count = 0;
        let mut stack = vec![node];
        while let Some(node) = stack.pop() {
            count += 1;
            if let Some(kids) = nodes.children(node) {
                stack.extend(kids.iter());
            }
        }
        count
    };
    let mut out = Vec::new();
    let mut stack = vec![harness.root()];
    while let Some(node) = stack.pop() {
        if let Some(frame) = harness.body::<TileFrameBody<MonitorTiles>>(node) {
            out.push((frame.tier(), below(node)));
        }
        if let Some(kids) = nodes.children(node) {
            let kids: Vec<NodeId> = kids.iter().collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    out
}

/// The tile frames' tiers, in tree order.
fn tiers(harness: &Harness) -> Vec<Option<Tier>> {
    frames(harness).into_iter().map(|(tier, _)| tier).collect()
}

/// At 1280 points the CPU charts are wide, the gauges at their top tier and
/// the log in two columns. At 1040, come from 1280, the charts are 508
/// points, inside their 16-point band, and stay wide, where a fresh 1040
/// window shows them compact; the gauges, 250 points, fall a tier. At 1000
/// the charts are compact; at 900 the log is in one column; back at 1280
/// all is as it was. Each step is one frame, and each content is the one
/// a fresh window builds for its kind and tier.
#[test]
fn the_monitor_follows_its_tiers_as_the_window_resizes() {
    let t = |n| Some(Tier(n));
    // What a fresh window builds under each kind's frame at each tier.
    let mut shapes: HashMap<(TileKind, Option<Tier>), usize> = HashMap::new();
    for width in [1_280, 1_000, 900] {
        for (i, frame) in frames(&monitor(width)).into_iter().enumerate() {
            let known = *shapes.entry((TILES[i], frame.0)).or_insert(frame.1);
            assert_eq!(known, frame.1, "one shape a kind and tier");
        }
    }
    let mut harness = monitor(1_280);
    // Draw order: CPU, memory, network, log, memory, CPU.
    assert_eq!(tiers(&harness), [t(1), t(2), t(2), t(1), t(2), t(1)]);
    assert_eq!(tiers(&monitor(1_040)), [t(0), t(1), t(1), t(1), t(1), t(0)]);
    for (width, want) in [
        (1_040, [t(1), t(1), t(1), t(1), t(1), t(1)]),
        (1_000, [t(0), t(1), t(1), t(1), t(1), t(0)]),
        (900, [t(0), t(1), t(1), t(0), t(1), t(0)]),
        (1_280, [t(1), t(2), t(2), t(1), t(2), t(1)]),
    ] {
        harness.resize_logical(width as f32, 800.0, 1.0);
        let step = harness.step();
        assert_eq!(step.frames, 1, "one frame at {width}");
        assert_eq!(tiers(&harness), want, "at {width}");
        for (i, (tier, count)) in frames(&harness).into_iter().enumerate() {
            assert_eq!(
                shapes.get(&(TILES[i], tier)),
                Some(&count),
                "tile {i}'s content at {width} is its tier's"
            );
        }
    }
}
