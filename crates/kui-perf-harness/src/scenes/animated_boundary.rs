//! `AnimatedBoundaryScene` — animated outer transform wrapping a
//! stable `.repaint_boundary()` subtree.
//!
//! Designed specifically to expose the C1-Phase-4 boundary-raster-cache
//! win. The scene constructs a fixed-shape inner subtree (held as a
//! `CanvasView` with stable `Arc<DrawFn>` identity so the wrapping
//! `RepaintBoundary` keeps its cache valid across rebuilds), wraps that
//! in a custom `AnimatedTranslate` element that pushes a translate
//! transform that varies per frame on a triangle wave, and ticks the
//! transform from the harness's per-frame `tick()` hook.
//!
//! Pre-C1-Phase-4 behavior: each tick changes the outer transform →
//! Phase 3 bakes the delta into the cached primitive stream during
//! replay → the GPU side's `bounds_of_primitives` returns a shifted
//! AABB → `handle_cache_hit_bookkeeping` sees `paint_bounds` drift
//! → demotes the boundary raster snapshot → re-promotion needs another
//! `PROMOTION_THRESHOLD` consecutive cache hits. The snapshot churns
//! demote→re-capture→3-hit-promote forever and never stabilises.
//!
//! Post-C1-Phase-4 behavior: drift detection distinguishes
//! translate-only (size match, just shifted origin) from real geometry
//! change (size differs). Translate-only refreshes `entry.paint_bounds`
//! without demoting → snapshot composite emits at the up-to-date
//! `paint_bounds` → no re-tessellation, no re-capture, just one
//! textured quad composite per frame.
//!
//! Primitive count per frame inside the boundary: ~125
//! - 1 outer-frame fill_rect
//! - 60 card-background fill_rects (5 rows × 12 cols)
//! - 60 sparkline polylines (16 points each, stable shape per card)
//! - 4 horizontal dashed gridlines on the header strip

use std::sync::atomic::{AtomicU64, Ordering};

use kui::CanvasView;
use kui::component::AnyView;
use kui::composites::RepaintBoundary;
use kui::layout::Size;
use kui::render::RenderContext;
use kui::state::Observable;
use kui::style::Color;
use kui::{Reactive, ReactiveContext};

use crate::scene::Scene;
use crate::scenes::helpers::{AnimatedTranslate, triangle_wave};

const CARD_ROWS: usize = 5;
const CARD_COLS: usize = 12;
const SPARKLINE_SAMPLES: usize = 16;
const HEADER_HEIGHT: f32 = 64.0;

pub struct AnimatedBoundaryScene {
    tick: Observable<u64>,
    frame_counter: AtomicU64,
    /// Stable inner draw closure held as a `CanvasView` whose
    /// `Arc<DrawFn>` identity persists across scope rebuilds.
    /// `self.stable_inner.clone()` clones the inner `Arc`, so the
    /// wrapping `RepaintBoundary`'s reconcile reports `changed=false`
    /// via `Arc::ptr_eq` and the cache survives. Reconstructing
    /// `CanvasView::new(...)` per scope run would defeat the
    /// boundary cache and the scene would measure nothing useful.
    stable_inner: CanvasView,
}

impl AnimatedBoundaryScene {
    pub fn new() -> Self {
        Self {
            tick: Observable::new(0u64),
            frame_counter: AtomicU64::new(0),
            stable_inner: CanvasView::new(draw_stable_subtree),
        }
    }

    /// Exposed for the windowed driver — see the matching method on
    /// `RealisticDashboardScene`.
    #[allow(dead_code)]
    pub fn tick_observable(&self) -> &Observable<u64> {
        &self.tick
    }
}

impl Default for AnimatedBoundaryScene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene for AnimatedBoundaryScene {
    fn name(&self) -> &'static str {
        "animated_boundary"
    }

    fn size(&self) -> (f32, f32) {
        (1280.0, 800.0)
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let tick = self.tick.clone();
        let stable_inner = self.stable_inner.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let tx = triangle_wave(ctx.read(&tick), 200, 100.0);
            AnimatedTranslate {
                translate: (tx, 0.0),
                child: RepaintBoundary::new(stable_inner.clone()),
            }
        }))
    }

    fn tick(&self, frame: u64) {
        self.frame_counter.fetch_add(1, Ordering::Relaxed);
        self.tick.set(frame);
    }
}

/// Stable draw routine — captures NO per-frame state. Same primitives
/// emitted every call; the wrapping `RepaintBoundary` therefore sees
/// a bytewise-identical primitive stream across frames (post-Phase-3
/// delta application).
fn draw_stable_subtree(ctx: &mut RenderContext, size: Size) {
    use kui::layout::{Point, Rect};
    use kui::style::{DashPattern, Stroke};

    ctx.fill_rect(
        Rect::from_xywh(0.0, 0.0, size.width, size.height),
        Color::rgb(0x12, 0x18, 0x22),
    );

    let grid_stroke = Stroke::new(Color::rgba(0xff, 0xff, 0xff, 0x14), 1.0);
    let dash = DashPattern::new(6.0, 4.0);
    for i in 1..5 {
        let y = HEADER_HEIGHT * (i as f32 / 5.0);
        ctx.draw_dashed_line(
            Point::new(8.0, y),
            Point::new(size.width - 8.0, y),
            grid_stroke,
            dash,
        );
    }

    let pad = 8.0;
    let cell_w = (size.width - pad * 2.0) / CARD_COLS as f32;
    let cell_h = ((size.height - HEADER_HEIGHT) - pad * 2.0) / CARD_ROWS as f32;
    for row in 0..CARD_ROWS {
        for col in 0..CARD_COLS {
            let x = pad + col as f32 * cell_w;
            let y = HEADER_HEIGHT + pad + row as f32 * cell_h;
            draw_card(ctx, x, y, cell_w - 4.0, cell_h - 4.0, row * CARD_COLS + col);
        }
    }
}

#[allow(clippy::many_single_char_names)]
fn draw_card(ctx: &mut RenderContext, x: f32, y: f32, w: f32, h: f32, seed: usize) {
    use kui::layout::{Point, Rect};
    use kui::style::Stroke;

    ctx.fill_rect(
        Rect::from_xywh(x, y, w, h),
        Color::rgba(0x1c, 0x2a, 0x3c, 0xe6),
    );

    // Stable sparkline — shape is a function of `seed` only, not tick.
    let inset = 6.0;
    let inner_x = x + inset;
    let inner_y = y + inset;
    let inner_w = (w - 2.0 * inset).max(1.0);
    let inner_h = (h - 2.0 * inset).max(1.0);
    let stroke = Stroke::new(
        if seed.is_multiple_of(2) {
            Color::rgb(0xa6, 0xe3, 0xa1)
        } else {
            Color::rgb(0xf3, 0x8b, 0xa8)
        },
        1.5,
    );
    let mut pts = [Point::ZERO; SPARKLINE_SAMPLES];
    for (i, slot) in pts.iter_mut().enumerate() {
        let t = (seed as f32 + i as f32) * 0.30;
        let px = inner_x + (i as f32 / (SPARKLINE_SAMPLES - 1) as f32) * inner_w;
        let py = inner_y + inner_h * 0.5 + (t.sin() * inner_h * 0.40);
        *slot = Point::new(px, py);
    }
    ctx.draw_path(&pts, false, Some(stroke));
}

// AnimatedTranslate lives in `helpers.rs` (sibling) — shared with
// `animated_boundary_heavy`. See A6 / ADR-007 for the open question
// of promoting a `.transform()` modifier to the kui crate.
