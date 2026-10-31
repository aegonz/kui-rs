//! How many nodes one write visits in a 10,000-node tree (KUI v2 A5, T0).
//!
//! The core design's §2 rule 8 wants the cost of one write to follow the
//! work it causes, not the size of the tree. This test records today's
//! number as a baseline: a 1,430-row watchlist in a `ScrollView` (10,020
//! elements), one price write in one row, and the nodes each pass visits in
//! the frame that applies it. The counters come from the
//! `incremental-oracle` feature (`kui::incremental_oracle::visits`: the
//! reconcile, layout and render passes, plus the container's whole-tree
//! bookkeeping walks, the routing-id census, the spatial-index collection
//! and the dirty-path index) and the harness's own paint-walk counters. The
//! AccessKit walk runs only while assistive technology is active, which it
//! never is in the harness, so it is not counted.
//!
//! It asserts what a write must never cost (a frame with nothing to apply
//! rebuilds and lays out nothing, a write rebuilds only the path down to its
//! scope and leaves nothing for the next frame, no pass visits a node more
//! than a few times) and prints the rest. The harness renders on every pump,
//! where a window produces no frame without demand, so render visits are the
//! floor of any frame that does render, not the cost of an idle window. The
//! numbers are recorded in
//! `docs/superpowers/plans/2026-10-17-kui-v2-a5-oracle.md`; a v2 change that
//! moves them should update that baseline, not this test.

use kui::incremental_oracle::{self, Visits};
use kui::prelude::*;
use kui::{DynView, Reactive, ReactiveContext};
use kui_test::Harness;

/// Rows in the watchlist. Each row mounts seven elements (eight with a
/// price scope), so the tree holds 10,020; the test counts them.
const ROWS: usize = 1_430;

/// The row whose price scope the visible write targets (in the viewport).
const VISIBLE_ROW: usize = 5;

/// The row whose price scope the off-screen write targets.
const OFFSCREEN_ROW: usize = 1_200;

/// A loose ceiling on any pass's visits per tree node in one frame. Today's
/// passes stay at or under one visit per node (see the plan doc); this only
/// trips if a pass starts walking the tree several times over.
const VISITS_PER_NODE_CEILING: u64 = 4;

/// A loose ceiling on the views one write rebuilds: the scope and the
/// ancestors its dirty mark passes through (ten today), never the list.
const MAX_PATH_REBUILDS: u64 = 32;

fn format_price(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

fn row_view(index: usize, price: Option<Observable<i64>>) -> DynView {
    let price_view = match price {
        Some(price) => DynView::new(Box::new(Reactive::scope(
            move |cx: &mut ReactiveContext<'_>| TextView::new(format_price(cx.read(&price))),
        ))),
        None => DynView::new(Box::new(TextView::new(format_price(10_000 + index as i64)))),
    };
    DynView::new(Box::new(
        HStack::new((
            TextView::new(format!("SYM{index:04}")),
            TextView::new("NASDAQ"),
            price_view,
            TextView::new("+0.25%"),
        ))
        .spacing(8.0),
    ))
}

fn watchlist(visible: Observable<i64>, offscreen: Observable<i64>) -> impl View {
    let indices: Vec<usize> = (0..ROWS).collect();
    ScrollView::new(
        VStack::new((ForEach::new(
            indices,
            |index: &usize| *index,
            move |index: &usize| {
                let price = match *index {
                    VISIBLE_ROW => Some(visible.clone()),
                    OFFSCREEN_ROW => Some(offscreen.clone()),
                    _ => None,
                };
                row_view(*index, price)
            },
        ),))
        .spacing(2.0)
        .fill_width(),
    )
    .fill_width()
    .fill_height()
}

fn count_nodes(element: &dyn AnyElement) -> u64 {
    1 + element
        .children()
        .iter()
        .map(|child| count_nodes(child.as_element()))
        .sum::<u64>()
}

/// One frame's visits plus the harness's paint-walk counters over it.
#[derive(Debug)]
struct FrameCost {
    visits: Visits,
    paint_mark_visits: u64,
    paint_clear_visits: u64,
    full_relayouts: u64,
}

/// Run one `pump` and return what it visited.
fn measured_pump(h: &mut Harness) -> FrameCost {
    let paint_mark = h.paint_mark_visits();
    let paint_clear = h.paint_clear_visits();
    let full_relayouts = h.full_relayout_passes();
    incremental_oracle::reset_visits();
    h.pump();
    FrameCost {
        visits: incremental_oracle::visits(),
        paint_mark_visits: h.paint_mark_visits() - paint_mark,
        paint_clear_visits: h.paint_clear_visits() - paint_clear,
        full_relayouts: h.full_relayout_passes() - full_relayouts,
    }
}

fn report(label: &str, nodes: u64, cost: &FrameCost) {
    let v = cost.visits;
    eprintln!(
        "[a5-t0] {label}: nodes {nodes}; reconcile visits {}, rebuilds {}; layout visits {} \
         ({} cache hits), layout runs {}; render visits {}; paint-mark visits {}, paint-clear \
         visits {}; routing-walk visits {}, spatial-walk visits {}, dirty-path-walk visits {}; \
         full relayouts {}",
        v.reconcile_visits,
        v.rebuild_runs,
        v.layout_visits,
        v.layout_hits,
        v.layout_runs,
        v.render_visits,
        cost.paint_mark_visits,
        cost.paint_clear_visits,
        v.routing_walk_visits,
        v.spatial_walk_visits,
        v.dirty_path_walk_visits,
        cost.full_relayouts,
    );
}

fn assert_no_pass_walks_the_tree_repeatedly(label: &str, nodes: u64, cost: &FrameCost) {
    let ceiling = nodes * VISITS_PER_NODE_CEILING;
    let v = cost.visits;
    for (pass, count) in [
        ("reconcile", v.reconcile_visits),
        ("layout", v.layout_visits),
        ("render", v.render_visits),
        ("paint mark", cost.paint_mark_visits),
        ("paint clear", cost.paint_clear_visits),
        ("routing walk", v.routing_walk_visits),
        ("spatial walk", v.spatial_walk_visits),
        ("dirty-path walk", v.dirty_path_walk_visits),
    ] {
        assert!(
            count <= ceiling,
            "{label}: the {pass} pass visited {count} nodes in a {nodes}-node tree, \
             over {VISITS_PER_NODE_CEILING} per node",
        );
    }
}

/// Assert a frame rebuilt, laid out and walked nothing. Its render visits
/// are not checked: the harness renders every pump.
fn assert_rebuilt_and_laid_out_nothing(label: &str, cost: &FrameCost) {
    let v = cost.visits;
    assert_eq!(
        (
            v.reconcile_visits,
            v.rebuild_runs,
            v.layout_visits,
            v.layout_runs,
            v.routing_walk_visits,
            v.spatial_walk_visits,
            v.dirty_path_walk_visits,
        ),
        (0, 0, 0, 0, 0, 0, 0),
        "{label}: a frame with nothing to apply should rebuild, lay out and walk nothing",
    );
}

/// Write `price` once and measure the frame that applies it, then check the
/// write left no further work behind.
fn measure_write(h: &mut Harness, nodes: u64, label: &str, price: &Observable<i64>) {
    price.set(price.peek() + 1);
    let cost = measured_pump(h);
    report(label, nodes, &cost);
    assert!(
        (1..=MAX_PATH_REBUILDS).contains(&cost.visits.rebuild_runs),
        "{label}: one price write should rebuild the path down to its scope, not {} views",
        cost.visits.rebuild_runs,
    );
    assert_eq!(
        cost.full_relayouts, 0,
        "{label}: a content write must not discard the layout cache"
    );
    assert_no_pass_walks_the_tree_repeatedly(label, nodes, &cost);

    let next = format!("{label}, next frame");
    let after = measured_pump(h);
    report(&next, nodes, &after);
    assert_rebuilt_and_laid_out_nothing(&next, &after);
}

#[test]
fn one_write_in_a_ten_thousand_node_tree() {
    let visible = Observable::new(10_000_i64 + VISIBLE_ROW as i64);
    let offscreen = Observable::new(10_000_i64 + OFFSCREEN_ROW as i64);
    let view_visible = visible.clone();
    let view_offscreen = offscreen.clone();
    incremental_oracle::reset_visits();
    let mut h = Harness::builder()
        .legacy_pump()
        .size(800.0, 600.0)
        .deterministic_font()
        .record_dispatch(false)
        .build(move || Box::new(watchlist(view_visible.clone(), view_offscreen.clone())));
    h.pump_until_idle();
    let mount = FrameCost {
        visits: incremental_oracle::visits(),
        paint_mark_visits: h.paint_mark_visits(),
        paint_clear_visits: h.paint_clear_visits(),
        full_relayouts: h.full_relayout_passes(),
    };
    let nodes = {
        let root = h
            .container_mut()
            .reconciler()
            .root()
            .expect("the watchlist mounted");
        count_nodes(root)
    };
    report("mount (build and settle)", nodes, &mount);
    assert!(
        nodes >= 10_000,
        "the tree should hold at least 10,000 nodes, not {nodes}"
    );

    let quiet = measured_pump(&mut h);
    report("frame with nothing to apply", nodes, &quiet);
    assert_rebuilt_and_laid_out_nothing("frame with nothing to apply", &quiet);

    measure_write(&mut h, nodes, "visible price write", &visible);
    measure_write(&mut h, nodes, "off-screen price write", &offscreen);
}
