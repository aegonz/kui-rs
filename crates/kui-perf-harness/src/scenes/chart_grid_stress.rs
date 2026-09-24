//! `ChartGridStressScene` — wraps the existing
//! `examples/chart_grid_stress.rs` workload behind the [`Scene`] trait.
//!
//! 12×8 candlestick chart grid, 96 charts, ~3300 primitives per frame.
//! Drives through both offscreen and windowed modes with the same
//! aggregation pipeline. Used as the reference "stress" workload —
//! heavier than `RealisticDashboardScene`, lighter than synthetic
//! worst-case.
//!
//! Primitive shape per frame:
//! - 672 dashed gridlines (96 charts × 7 lines)
//! - 1536 wick lines (96 × 16 candles)
//! - 1536 filled rects (96 × 16 candle bodies)
//! - 96 PathAA polylines (one moving-average per chart)

use std::sync::atomic::{AtomicU64, Ordering};

use kui::CanvasView;
use kui::component::AnyView;
use kui::layout::{Point, Rect, Size};
use kui::render::RenderContext;
use kui::state::Observable;
use kui::style::{Color, DashPattern, Stroke};
use kui::{Reactive, ReactiveContext};

use crate::scene::Scene;

const COLS: usize = 12;
const ROWS: usize = 8;
const CANDLES_PER_CHART: usize = 16;
const GRIDLINES_PER_CHART: usize = 8;

pub struct ChartGridStressScene {
    tick: Observable<u64>,
    frame_counter: AtomicU64,
}

impl ChartGridStressScene {
    pub fn new() -> Self {
        Self {
            tick: Observable::new(0u64),
            frame_counter: AtomicU64::new(0),
        }
    }

    /// Exposed for the windowed driver — see the matching method on
    /// `RealisticDashboardScene` for rationale.
    pub fn tick_observable(&self) -> &Observable<u64> {
        &self.tick
    }
}

impl Default for ChartGridStressScene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene for ChartGridStressScene {
    fn name(&self) -> &'static str {
        "chart_grid_stress"
    }

    fn size(&self) -> (f32, f32) {
        (1200.0, 800.0)
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let tick = self.tick.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let current_tick = ctx.read(&tick);
            CanvasView::new(move |ctx, size| {
                let phase = (current_tick % 600) as f32 / 60.0;
                draw_chart_grid(ctx, size, phase);
            })
        }))
    }

    fn tick(&self, frame: u64) {
        self.frame_counter.fetch_add(1, Ordering::Relaxed);
        self.tick.set(frame);
    }
}

/// Public re-export of the chart-grid draw routine.
///
/// Both the offscreen `CanvasView` closure (constructed inside
/// `Scene::root_blueprint`) and the windowed driver's per-scene factory
/// call into this so the workload is identical between modes.
pub fn draw_chart_grid_pub(ctx: &mut RenderContext, size: Size, phase: f32) {
    draw_chart_grid(ctx, size, phase);
}

fn draw_chart_grid(ctx: &mut RenderContext, size: Size, phase: f32) {
    let cell_w = size.width / COLS as f32;
    let cell_h = size.height / ROWS as f32;
    for row in 0..ROWS {
        for col in 0..COLS {
            let x = col as f32 * cell_w;
            let y = row as f32 * cell_h;
            let chart_phase = phase + (row * COLS + col) as f32 * 0.05;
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
