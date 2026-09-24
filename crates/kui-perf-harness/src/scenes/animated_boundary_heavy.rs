//! `AnimatedBoundaryHeavyScene` — like `AnimatedBoundaryScene` but with
//! the full `chart_grid_stress` workload (~3,840 primitives) as the
//! boundary's inner content.
//!
//! The 125-primitive `AnimatedBoundaryScene` proves Phase 4
//! correctness but the wall-time delta lives in the noise floor —
//! the boundary-geometry retained cache already eliminates per-frame
//! tessellation, and saving a handful of segment draws vs one
//! composite quad is sub-microsecond at that scale.
//!
//! At chart_grid_stress scale (96 candle charts, 672 dashed gridlines,
//! 1,536 wick lines, 1,536 filled rects, 96 paths = ~3,840 primitives,
//! ~75k vertices), Phase 4's effect is amplified by three multipliers:
//!
//! 1. **Snapshot capture cost** scales with primitive count. A
//!    chart_grid_stress capture writes ~75k vertices into a scratch
//!    texture via an offscreen render pass — a full ~5 ms of GPU work.
//!    Pre-Phase-4: this re-captures every ~4 frames (PROMOTION_THRESHOLD
//!    cycle). Post-Phase-4: captured once during warmup, reused forever
//!    under translate-only drift.
//!
//! 2. **Segment-draw count** scales with pipeline-kind diversity.
//!    chart_grid_stress hits LineAA (wicks + gridlines), Unified
//!    (candle bodies), and PathAA (moving-average curves) — three
//!    segments per frame become one textured quad composite.
//!
//! 3. **Boundary geometry cache version churn**: when the snapshot
//!    demotes, the boundary geometry cache is consulted for replay
//!    instead. Per-frame demote → enter cache-miss path → re-snapshot
//!    on the next frame. Phase 4 keeps the snapshot warm so this
//!    cycle stops.
//!
//! The stable inner content captures `chart_grid_stress::draw_chart_grid_pub`
//! with `phase=0` — the chart shape is identical across frames. Only
//! the outer translate animates, which is exactly Phase 4's target
//! workload.

use std::sync::atomic::{AtomicU64, Ordering};

use kui::CanvasView;
use kui::component::AnyView;
use kui::composites::RepaintBoundary;
use kui::state::Observable;
use kui::{Reactive, ReactiveContext};

use crate::scene::Scene;
use crate::scenes::chart_grid_stress::draw_chart_grid_pub;
use crate::scenes::helpers::{AnimatedTranslate, triangle_wave};

pub struct AnimatedBoundaryHeavyScene {
    tick: Observable<u64>,
    frame_counter: AtomicU64,
    /// Stable chart-grid draw closure. `phase=0` is hard-coded so the
    /// chart shape doesn't vary across frames — the wrapping
    /// `RepaintBoundary` keeps its cache valid, the outer translate
    /// alone animates, and Phase 4's translate-only fast path is
    /// exercised every frame.
    stable_inner: CanvasView,
}

impl AnimatedBoundaryHeavyScene {
    pub fn new() -> Self {
        Self {
            tick: Observable::new(0u64),
            frame_counter: AtomicU64::new(0),
            stable_inner: CanvasView::new(|ctx, size| {
                draw_chart_grid_pub(ctx, size, 0.0);
            }),
        }
    }

    /// Exposed for the windowed driver — see the matching method on
    /// `RealisticDashboardScene`.
    #[allow(dead_code)]
    pub fn tick_observable(&self) -> &Observable<u64> {
        &self.tick
    }
}

impl Default for AnimatedBoundaryHeavyScene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene for AnimatedBoundaryHeavyScene {
    fn name(&self) -> &'static str {
        "animated_boundary_heavy"
    }

    fn size(&self) -> (f32, f32) {
        (1200.0, 800.0)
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
