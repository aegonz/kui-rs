//! The replica chart mounts, attaches its feed, retains six sections and draws a crosshair.

use std::sync::Arc;

use kui_canary::chart::ReplicaChart;
use kui_canary::feed::{ChartFeed, FeedConfig};
use kui_canary::probe::move_pointer;
use kui_canary::weights::ReplicaWeights;
use kui_test::Harness;

fn chart_harness(config: FeedConfig) -> (Harness, Arc<ChartFeed>) {
    let weights = ReplicaWeights::default();
    let feed = ChartFeed::new(&weights, config);
    let view_feed = Arc::clone(&feed);
    let mut harness = Harness::builder()
        .legacy_pump()
        .size(900.0, 600.0)
        .build(move || Box::new(ReplicaChart::new(view_feed, &weights)));
    harness.pump_until_idle();
    (harness, feed)
}

#[test]
fn the_chart_emits_six_retained_sections() {
    let (mut harness, _feed) = chart_harness(FeedConfig::STILL);
    let slices = harness
        .container_mut()
        .render_recorded()
        .boundary_slices()
        .len();
    assert_eq!(slices, 6);
}

#[test]
fn a_feed_publish_dirties_the_mounted_chart() {
    let (harness, feed) = chart_harness(FeedConfig::STILL);
    assert!(!harness.dirty_registry().has_dirty());
    feed.publish_tick();
    assert!(
        harness.dirty_registry().has_dirty(),
        "a publish must mark the chart for paint"
    );
}

#[test]
fn a_pointer_move_draws_the_crosshair() {
    let (mut harness, _feed) = chart_harness(FeedConfig::STILL);
    let before = harness.container_mut().render_recorded().primitives().len();
    move_pointer(&mut harness, 300.0, 200.0);
    harness.pump();
    let after = harness.container_mut().render_recorded().primitives().len();
    assert!(
        after >= before + 4,
        "crosshair primitives: before {before}, after {after}"
    );
}
