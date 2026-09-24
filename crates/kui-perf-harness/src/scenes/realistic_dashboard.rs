//! `RealisticDashboardScene` — a curated mix of layout primitives and
//! drawn shapes.
//!
//! Designed to be a slimmer, more "app-shaped" counterpart to
//! `chart_grid_stress`, exercising the same render pipeline
//! (tessellation + line AA + dashed lines + filled rects + path AA)
//! at a more dashboard-realistic primitive count.
//!
//! The scene mints a tick `Observable<u64>` and reads it inside a narrow
//! `Reactive::scope` so the harness's per-frame `tick()` drives a
//! localized rebuild and re-render. Animations themselves are simulated through
//! phase math inside the CanvasView closure rather than the framework
//! animation subsystem — this keeps the scene free of the
//! `SchedulerBinding` plumbing that AnimationController construction
//! would need, while still surfacing non-zero values on A15's
//! animation counters whenever a real animation lives elsewhere in
//! the workload (e.g. the windowed driver's chart_grid_stress also
//! activates the animation system through other modifier paths).
//!
//! Primitive count per frame (60 cards × inner content):
//! - 60 filled rounded rects (card backgrounds)
//! - 60 polylines × 16 samples each (sparklines)
//! - ~5 horizontal dashed gridlines on the header strip
//! - 1 outer-frame rect
//!
//! Comparable to a small dashboard screen; ~5x cheaper than
//! chart_grid_stress's 96 candle charts.

use std::sync::atomic::{AtomicU64, Ordering};

use kui::CanvasView;
use kui::component::AnyView;
use kui::state::Observable;
use kui::style::Color;
use kui::{Reactive, ReactiveContext};

use crate::scene::Scene;

const CARD_ROWS: usize = 5;
const CARD_COLS: usize = 12;
const SPARKLINE_SAMPLES: usize = 16;

pub struct RealisticDashboardScene {
    tick: Observable<u64>,
    frame_counter: AtomicU64,
}

impl RealisticDashboardScene {
    pub fn new() -> Self {
        Self {
            tick: Observable::new(0u64),
            frame_counter: AtomicU64::new(0),
        }
    }

    /// Exposed for the windowed driver, which needs the concrete
    /// Observable to read from inside its retained reactive scene scope
    /// without going through the `Box<dyn AnyView>` shape that the
    /// offscreen Harness uses.
    pub fn tick_observable(&self) -> &Observable<u64> {
        &self.tick
    }
}

impl Default for RealisticDashboardScene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene for RealisticDashboardScene {
    fn name(&self) -> &'static str {
        "realistic_dashboard"
    }

    fn size(&self) -> (f32, f32) {
        (1280.0, 800.0)
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let tick = self.tick.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let current_tick = ctx.read(&tick);
            CanvasView::new(move |ctx, size| {
                draw_dashboard(ctx, size, current_tick);
            })
        }))
    }

    fn tick(&self, frame: u64) {
        self.frame_counter.fetch_add(1, Ordering::Relaxed);
        self.tick.set(frame);
    }
}

/// Public re-export of the dashboard draw routine.
///
/// Both the offscreen `CanvasView` closure (constructed inside
/// `Scene::root_blueprint`) and the windowed driver's per-scene factory
/// call into this so the visual workload is identical between modes.
pub fn draw_dashboard_pub(
    ctx: &mut kui::render::RenderContext,
    size: kui::layout::Size,
    tick: u64,
) {
    draw_dashboard(ctx, size, tick);
}

fn draw_dashboard(ctx: &mut kui::render::RenderContext, size: kui::layout::Size, tick: u64) {
    use kui::layout::{Point, Rect};
    use kui::style::Stroke;

    // Outer frame rect.
    ctx.fill_rect(
        Rect::from_xywh(0.0, 0.0, size.width, size.height),
        Color::rgb(0x11, 0x18, 0x22),
    );

    // Header band: dashed gridlines.
    let header_h = 64.0;
    let grid_stroke = Stroke::new(Color::rgba(0xff, 0xff, 0xff, 0x18), 1.0);
    let dash = kui::style::DashPattern::new(6.0, 4.0);
    for i in 1..6 {
        let y = header_h * (i as f32 / 6.0);
        ctx.draw_dashed_line(
            Point::new(8.0, y),
            Point::new(size.width - 8.0, y),
            grid_stroke,
            dash,
        );
    }

    // Card grid.
    let pad = 8.0;
    let cell_w = (size.width - pad * 2.0) / CARD_COLS as f32;
    let cell_h = ((size.height - header_h) - pad * 2.0) / CARD_ROWS as f32;
    for row in 0..CARD_ROWS {
        for col in 0..CARD_COLS {
            let x = pad + col as f32 * cell_w;
            let y = header_h + pad + row as f32 * cell_h;
            let card_index = (row * CARD_COLS + col) as u64;
            draw_card(
                ctx,
                x,
                y,
                cell_w - 4.0,
                cell_h - 4.0,
                tick.wrapping_add(card_index),
            );
        }
    }
}

#[allow(clippy::many_single_char_names)]
fn draw_card(ctx: &mut kui::render::RenderContext, x: f32, y: f32, w: f32, h: f32, tick: u64) {
    use kui::layout::{Point, Rect};
    use kui::style::Stroke;

    // Card background — flat rect (simulates rounded card without
    // requiring the corner-radius path). Cheap to tessellate, and we
    // want to bias the workload toward path AA which dominates real
    // chart rendering.
    ctx.fill_rect(
        Rect::from_xywh(x, y, w, h),
        Color::rgba(0x1c, 0x2a, 0x3c, 0xe6),
    );

    // Sparkline polyline.
    let inset = 6.0;
    let inner_x = x + inset;
    let inner_y = y + inset;
    let inner_w = (w - 2.0 * inset).max(1.0);
    let inner_h = (h - 2.0 * inset).max(1.0);
    let stroke = Stroke::new(
        if tick.is_multiple_of(2) {
            Color::rgb(0xa6, 0xe3, 0xa1)
        } else {
            Color::rgb(0xf3, 0x8b, 0xa8)
        },
        1.5,
    );
    let mut pts = Vec::with_capacity(SPARKLINE_SAMPLES);
    for i in 0..SPARKLINE_SAMPLES {
        let t = (tick as f32 + i as f32) * 0.30;
        let px = inner_x + (i as f32 / (SPARKLINE_SAMPLES - 1) as f32) * inner_w;
        let py = inner_y + inner_h * 0.5 + (t.sin() * inner_h * 0.40);
        pts.push(Point::new(px, py));
    }
    ctx.draw_path(&pts, false, Some(stroke));
}
