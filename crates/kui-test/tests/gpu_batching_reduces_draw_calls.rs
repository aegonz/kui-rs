//! Regression: pin the per-frame draw-call count for the candle-stick
//! chart grid workload so a regression in batching is caught early.
//!
//! Workload: a 12×8 candle-stick chart grid (mirrors
//! `kui-perf-harness::scenes::chart_grid_stress`):
//! - 7 dashed gridlines per chart × 96 charts = 672 LineAA prims
//! - 16 wick lines per chart × 96 = 1,536 LineAA prims
//! - 16 candle bodies per chart × 96 = 1,536 Unified rect prims
//! - 1 moving-average polyline per chart × 96 = 96 PathAA prims
//!
//! After Phase C.3.3 the renderer's v2 dispatch path (`batch_sort` +
//! `draw_order` + `occlusion`) is the only path. v2 coalesces across
//! pipeline alternations within a scissor layer — opaque rects and
//! their LineAA wicks no longer alternate one batch per primitive.
//! The expected draw-call count drops from the pre-v2 legacy baseline
//! (~3,168) to a small fixed multiple of the number of pipeline tiers.
//!
//! This test pins v2's observed steady-state count. A regression that
//! materially exceeds it indicates either (a) the v2 batch_sort /
//! draw_order resolver isn't engaging, or (b) the contiguous coalescer
//! in `DrawBatch::push` regressed. Re-baseline this assertion if a
//! follow-up deliverable changes the dispatch architecture again.

#![cfg(all(feature = "pixels", feature = "metrics"))]

use kui::CanvasView;
use kui::component::AnyView;
use kui::layout::{Point, Rect, Size};
use kui::render::RenderContext;
use kui::style::{Color, DashPattern, Stroke};
use kui_test::Harness;

const COLS: usize = 12;
const ROWS: usize = 8;
const CANDLES_PER_CHART: usize = 16;
const GRIDLINES_PER_CHART: usize = 8;

fn draw_chart_grid_stress(ctx: &mut RenderContext, size: Size) {
    let cell_w = size.width / COLS as f32;
    let cell_h = size.height / ROWS as f32;
    for row in 0..ROWS {
        for col in 0..COLS {
            let x = col as f32 * cell_w;
            let y = row as f32 * cell_h;
            let chart_phase = (row * COLS + col) as f32 * 0.05;
            draw_one_chart(ctx, x, y, cell_w, cell_h, chart_phase);
        }
    }
}

#[allow(clippy::many_single_char_names)]
fn draw_one_chart(ctx: &mut RenderContext, x: f32, y: f32, w: f32, h: f32, phase: f32) {
    let pad = 6.0;
    let inner_x = x + pad;
    let inner_y = y + pad;
    let inner_w = (w - 2.0 * pad).max(1.0);
    let inner_h = (h - 2.0 * pad).max(1.0);

    let grid_stroke = Stroke::new(Color::rgba(255, 255, 255, 24), 1.0);
    let grid_dash = DashPattern::new(4.0, 4.0);
    for i in 1..GRIDLINES_PER_CHART {
        let gy = inner_y + inner_h * (i as f32 / GRIDLINES_PER_CHART as f32);
        ctx.draw_dashed_line(
            Point::new(inner_x, gy),
            Point::new(inner_x + inner_w, gy),
            grid_stroke,
            grid_dash,
        );
    }

    let wick_stroke = Stroke::new(Color::rgb(0xb4, 0xbe, 0xfe), 1.0);
    let body_w_outer = inner_w / CANDLES_PER_CHART as f32;
    let body_w = body_w_outer * 0.6;
    for i in 0..CANDLES_PER_CHART {
        let cx = inner_x + (i as f32 + 0.5) * body_w_outer;
        let t = phase + i as f32 * 0.3;
        let mid = inner_y + inner_h * 0.5;
        let high = mid - inner_h * 0.30 + t.sin() * inner_h * 0.10;
        let low = mid + inner_h * 0.30 + t.cos() * inner_h * 0.10;
        let open = mid + (t * 1.5).cos() * inner_h * 0.18;
        let close = mid + (t * 2.0).sin() * inner_h * 0.18;

        ctx.draw_line(Point::new(cx, high), Point::new(cx, low), wick_stroke);

        let body_top = open.min(close);
        let body_bot = open.max(close);
        let body_color = if close < open {
            Color::rgb(0xa6, 0xe3, 0xa1)
        } else {
            Color::rgb(0xf3, 0x8b, 0xa8)
        };
        ctx.fill_rect(
            Rect::from_xywh(
                cx - body_w * 0.5,
                body_top,
                body_w,
                (body_bot - body_top).max(1.0),
            ),
            body_color,
        );
    }

    let ma_stroke = Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.5);
    let mut ma_points = Vec::with_capacity(CANDLES_PER_CHART);
    for i in 0..CANDLES_PER_CHART {
        let cx = inner_x + (i as f32 + 0.5) * body_w_outer;
        let t = phase + i as f32 * 0.3;
        let cy = inner_y + inner_h * 0.5 + (t * 1.5).sin() * inner_h * 0.15;
        ma_points.push(Point::new(cx, cy));
    }
    ctx.draw_path(&ma_points, false, Some(ma_stroke));
}

#[test]
fn chart_grid_stress_uses_few_draw_calls() {
    let mut h =
        Harness::builder()
            .legacy_pump()
            .size(1200.0, 800.0)
            .build(|| -> Box<dyn AnyView> {
                Box::new(CanvasView::new(|ctx, size| {
                    draw_chart_grid_stress(ctx, size);
                }))
            });
    h.pump_until_idle();

    // Reset the metrics so we observe just one frame's worth of draws.
    kui::metrics::reset_metrics();
    let _ = h.render_to_image();
    let m = kui::metrics::collect_metrics();

    eprintln!(
        "chart_grid_stress: primitives={} draw_calls={} vertices={} indices={}",
        m.render_primitive_count, m.render_draw_calls, m.render_vertex_count, m.render_index_count,
    );

    assert!(
        m.render_primitive_count >= 3000,
        "test workload should emit ~3,840 primitives — got {}; \
         did the chart-grid setup regress?",
        m.render_primitive_count
    );

    // Sanity bound: even a worst-case 1:1 draw-per-primitive renderer
    // would emit < 5,000 draws here. Anything materially higher means
    // a draw path is double-counting or running multiple times per
    // primitive (multi-scissor damage, etc.).
    assert!(
        m.render_draw_calls > 0 && m.render_draw_calls < 5000,
        "draw count out of plausible range: got {}",
        m.render_draw_calls
    );

    // Phase C.3.3 baseline: v2 dispatch (batch_sort + draw_order +
    // occlusion) coalesces opaque-vs-translucent batches across
    // pipeline alternations, dropping draws from the pre-v2 ~3,168 to
    // a low double-digit number bounded by the number of distinct
    // (pipeline, opacity) regions in the scene.
    //
    // Observed at time of writing: 17 draws on 3,840 primitives
    // (4 pipeline tiers × roughly 2 opacity classes × a handful of
    // depth-noop boundary batches). The < 50 threshold leaves margin
    // for incidental additions but catches a regression that breaks
    // batch_sort's coalescing.
    assert!(
        m.render_draw_calls < 50,
        "expected v2-coalesced rendering to use < 50 draws per \
         frame, got {} ({} primitives). A regression here means \
         either `batch_sort` / `draw_order` isn't coalescing, or the \
         contiguous coalescer in `DrawBatch::push` regressed.",
        m.render_draw_calls,
        m.render_primitive_count,
    );
}

// The pre-C.3.3 tests that mutated `KUI_NEW_DISPATCH` to compare the
// legacy and new dispatch paths were removed when the legacy path
// went away (`new_dispatch_paths_produce_pixel_equivalent_output_on_chart_grid_stress`,
// `new_dispatch_path_reduces_draw_calls_on_chart_grid_stress`). The
// single-path behaviour is now exercised by the unconditional
// `chart_grid_stress_uses_few_draw_calls` above plus the workspace's
// pixel-stability suite.
