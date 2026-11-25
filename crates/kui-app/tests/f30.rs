//! A captured frame's metrics (`--features metrics`): a frame the harness
//! captures is a full present in the loop and in the harness's own timings
//! hub, with an exact presented time at the scripted vsync after its
//! present call. No report reads it: the hub is never registered, and the
//! harness writes neither process-wide sink (the registry of hubs, the
//! input-stamp counts).
//!
//! The hub's to-glass histograms stay empty: the harness sends events
//! straight into the window's channel, so the loop records no input stamp
//! and has no input to join a presented time to. The day it does, this
//! test fails and the ruling is read again.
//!
//! One test in its own binary: the registry and the stamp counts are
//! process-wide.
#![cfg(feature = "metrics")]

use std::sync::Arc;

use kui_app::testing::{Env, Harness};
use kui_core::node::LaneBits;
use kui_core::phase::lane::Paint;
use kui_core::phase::{Body, PAINT, PaintCx, Rd};
use kui_frame::timings::{
    FrameOutcome, FrameStage, FullRenderReason, PresentedSource, RenderOutcome,
};
use kui_host::event::{WindowEvent, WindowGeometry};
use kui_host::metrics::window_timings::{
    WindowTimings, register_window_timings, window_timings_sessions,
};
use kui_host::metrics::{InputLatencyHistograms, input_stamp_counts};
use kui_host::window::WindowId;

const FRAMES: usize = 8;

/// A root that paints a tile in the next slot every Paint, so each edit's
/// frame shows something new.
#[derive(Default)]
struct Turning(u16);

impl Body for Turning {
    fn paint(&mut self, _rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        self.0 = self.0.wrapping_add(1);
        cx.fill_rect([0.0, 0.0, 8.0, 8.0], kui_records::Paint::slot(self.0));
    }
}

#[test]
fn a_captured_frame_is_presented_in_the_harness_hub_and_read_by_no_report() {
    let period = Env::PANEL.period;
    let registered = Arc::new(WindowTimings::new(WindowId::next(), period, 16));
    let _registration = register_window_timings(&registered);
    let stamps = input_stamp_counts();

    let mut harness = Harness::new(Env::PANEL, Turning::default());
    let root = harness.root();
    let first = harness.timings().ring().total_committed();
    assert_eq!(first, 1, "the first frame");
    for _ in 0..FRAMES {
        harness.edit_body::<Turning, _>(root, LaneBits::from_bits(1 << PAINT), |_| ());
        harness.pointer_move(3.0, 4.0);
        assert_eq!(harness.step().frames, 1);
    }
    // The last frame's reading arrives at the next vsync.
    assert_eq!(harness.step().frames, 0);

    // No report reads the harness: the registry lists the registered hub
    // alone, and neither it nor the stamp counts moved.
    assert_eq!(window_timings_sessions(), vec![registered.session_id()]);
    assert_eq!(registered.ring().total_committed(), 0);
    assert_eq!(
        registered.input_latency(),
        InputLatencyHistograms::default()
    );
    assert_eq!(input_stamp_counts(), stamps);

    // The harness's hub: each frame submitted, its presented time the
    // drawable's exact reading, the first vsync after its present call,
    // one refresh after the frame before.
    let timings = harness.timings();
    assert_eq!(timings.ring().total_committed(), first + FRAMES as u64);
    assert_eq!(timings.input_latency(), InputLatencyHistograms::default());
    let mut records = Vec::new();
    timings.ring().latest(FRAMES, &mut records);
    assert_eq!(records.len(), FRAMES);
    let period_ns = u64::try_from(period.as_nanos()).expect("a period in ns");
    for record in &records {
        assert_eq!(record.outcome, FrameOutcome::Submitted, "{record:?}");
        assert_eq!(
            record.presented_source,
            PresentedSource::DrawablePresentedTime,
            "{record:?}"
        );
        let called = record
            .stamp(FrameStage::PresentCalled)
            .expect("a present call");
        assert!(
            record.presented_ns > called && record.presented_ns - called <= period_ns,
            "presented {} for a call at {called}",
            record.presented_ns
        );
    }
    for pair in records.windows(2) {
        let gap = pair[1].presented_ns - pair[0].presented_ns;
        assert!(gap.abs_diff(period_ns) <= 1, "{gap} ns between presents");
    }

    // End-to-end Ask 2 & Ask 6 on a drawing window (Metal adapter +
    // CoreWindow + WindowLoop + WindowTimings):
    // - opening max_drawable_px and DisplayChanged update at the same rate;
    // - opening Full(FullDelta), incremental Damaged(rects), resize
    //   Full(TargetChanged), and owed-repaint Identical all reach FrameTimings.
    let small = kui_app::Viewport {
        width: 200,
        height: 120,
        scale: 2.0,
    };
    let mut drawn = Harness::new(
        Env::PANEL
            .with_viewport(small)
            .with_max_drawable_px(Some((3024, 1964)))
            .with_pixels(),
        Turning::default(),
    );
    assert_eq!(drawn.core().max_drawable_px(), Some((3024, 1964)));

    let mut latest = Vec::new();
    drawn.timings().ring().latest(4, &mut latest);
    assert_eq!(latest.len(), 1);
    assert_eq!(
        latest[0].render_outcome,
        Some(RenderOutcome::Full(FullRenderReason::FullDelta)),
        "opening FULL frame"
    );

    // Partial paint change -> Damaged(rects >= 1).
    let drawn_root = drawn.root();
    drawn.edit_body::<Turning, _>(drawn_root, LaneBits::from_bits(1 << PAINT), |_| ());
    assert_eq!(drawn.step().frames, 1);
    latest.clear();
    drawn.timings().ring().latest(1, &mut latest);
    assert!(
        matches!(latest[0].render_outcome, Some(RenderOutcome::Damaged(n)) if n >= 1),
        "partial paint should record Damaged(rects): {:?}",
        latest[0].render_outcome
    );

    // Resize -> TargetChanged.
    drawn.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(160, 100, 2.0),
    });
    assert_eq!(drawn.step().frames, 1);
    latest.clear();
    drawn.timings().ring().latest(1, &mut latest);
    assert_eq!(
        latest[0].render_outcome,
        Some(RenderOutcome::Full(FullRenderReason::TargetChanged)),
        "resize refits target"
    );

    // RedrawRequested with no scene change -> Identical composite-only frame.
    drawn.send(WindowEvent::RedrawRequested);
    assert_eq!(drawn.step().frames, 1);
    latest.clear();
    drawn.timings().ring().latest(1, &mut latest);
    assert_eq!(
        latest[0].render_outcome,
        Some(RenderOutcome::Identical),
        "owed repaint composites unchanged target"
    );

    // DisplayChanged with a new max drawable pixel size reaches CoreWindow.
    drawn.send(WindowEvent::DisplayChanged {
        display: kui_frame::PaceDisplay {
            id: 1,
            period_ns,
            kind: kui_frame::RefreshKind::Adaptive,
        },
        max_drawable_px: Some((5120, 2880)),
    });
    drawn.step();
    assert_eq!(drawn.core().max_drawable_px(), Some((5120, 2880)));
}
