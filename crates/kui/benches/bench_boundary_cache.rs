//! Boundary-cache crossover benchmarks (plan A22).
//!
//! Pin the *primitive-count regime* at which the `RepaintBoundary`
//! cache-replay path becomes cheaper than fresh draw-call emission.
//! A19's empirical finding (recorded in the plan appendix dated
//! 2026-05-23) was that `LayerCache`-style replay regressed
//! `chart_grid_stress` render time by +40% — the cache machinery
//! overhead (boundary slice + `Primitive::clone()` × N) exceeded the
//! tessellation savings on simple dashed-line content. A20's
//! consumer-facing wiki page wants the crossover N grounded in
//! measurement rather than intuition; this bench feeds that page.
//!
//! Each `(primitive_kind, n)` pair runs two benches that emit the
//! same N primitives into a fresh `RenderContext` per iter:
//!
//! - `…/fresh/N` — call `ctx.draw_*` N times (tessellation +
//!   transform + Primitive construction every frame).
//! - `…/cached/N` — pre-build a `Vec<Primitive>` once, then per iter
//!   wrap a `with_repaint_boundary(id, cache_hit=true, replay)` that
//!   clones from the cached vec. Mirrors `RepaintBoundary::render`'s
//!   cache-hit path at `composites/repaint_boundary.rs:199-205`.
//!
//! Read the resulting `baseline.json` entries pairwise: the crossover
//! N for a given primitive kind is the smallest N at which
//! `cached/N` wall_ns_mean ≤ `fresh/N`. Below that N, the imperative
//! cache adds overhead; above it, the cache pays back.
//!
//! **Empirical finding (Darwin arm64, 2026-05-23)**: there is *no*
//! crossover for any of the three primitive kinds up to N=1000.
//! Cached is 3–22% slower than fresh across the whole sweep:
//!
//! | kind | N=10 | N=100 | N=1000 |
//! |---|---|---|---|
//! | line     | +9% | +18% | +22% |
//! | rect     | +14% | +14% | +16% |
//! | path_8pt | +7% | +8% | +3% |
//!
//! Why: `Primitive::clone()` is comparable in cost to `ctx.draw_*`
//! for these primitives — paths re-allocate their inner
//! `commands: Vec<PathCommand>` on clone, rects copy a `Paint` enum,
//! and lines just struct-copy. The gap narrows at path_8pt/N=1000
//! (1.03×) but never crosses. This empirically explains A19's
//! +40% regression on `chart_grid_stress`: the CPU-side
//! `with_repaint_boundary` machinery is a tax, not a win.
//!
//! The *real* cache benefit lives downstream — the
//! `Arc<Layer>::ptr_eq` short-circuit in `LayerTreeDiffer` and the
//! B5 raster-cache GPU path. Both require the proper
//! `RepaintBoundary` element wrapping (not just imperative
//! `with_repaint_boundary` at the `RenderContext` level), which
//! these benches deliberately exclude so the recording-layer cost
//! shape is visible in isolation.
//!
//! Out of scope: the constant Arc<Layer> resubmission cost in the
//! real cache-hit path (`submit_boundary_layer` at
//! `repaint_boundary.rs:214`) is *not* included here. It's an
//! N-independent additive cost (~one Arc::clone + push) and would
//! shift the crossover N up by a small constant; the GPU-side
//! tessellation skip that the resubmission unlocks is the lever
//! that actually changes the trade-off in practice.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use kui::alloc_counter::SystemCountingAllocator;
use kui::interaction::ElementId;
use kui::layout::{Point, Rect};
use kui::render::{BoundaryCaptureId, Primitive, RenderContext};
use kui::style::{Color, Stroke};

mod common;
use common::iter_custom_tracked;

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

/// Primitive counts swept per kind. Chosen to bracket the regime
/// where the chart-base layer in client-app operates (~few hundred
/// primitives) and the harness scenes' static sections operate
/// (chart_grid_stress at 672 dashed lines, realistic_dashboard at
/// ~66). 10 catches the "tiny static section" floor; 1000 catches
/// the "heavy static section" ceiling.
const NS: [usize; 3] = [10, 100, 1000];

// ---------------------------------------------------------------------------
// Per-iter emitters — kept identical between the fresh and cached paths
// modulo *what* they emit, so the only variable is the primitive
// construction path.
// ---------------------------------------------------------------------------

#[inline]
fn emit_lines_fresh(ctx: &mut RenderContext, n: usize) {
    let stroke = Stroke::new(Color::WHITE, 1.0);
    for i in 0..n {
        let x = (i as f32) * 2.0;
        ctx.draw_line(Point::new(x, 0.0), Point::new(x, 100.0), stroke);
    }
}

#[inline]
fn emit_rects_fresh(ctx: &mut RenderContext, n: usize) {
    for i in 0..n {
        let x = (i as f32) * 4.0;
        ctx.fill_rect(Rect::from_xywh(x, 0.0, 3.0, 20.0), Color::WHITE);
    }
}

/// 8-point polyline — a plausible chart-grid spark or short curve.
/// `draw_path` builds a fresh `PathPrimitive` with N `PathCommand`
/// entries each call; the cost scales with both N (paths-per-frame)
/// and K (points-per-path). K=8 chosen as the median of the chart
/// pipeline's path-emitting call sites.
#[inline]
fn emit_paths_fresh(ctx: &mut RenderContext, n: usize) {
    let stroke = Some(Stroke::new(Color::WHITE, 1.0));
    let mut points: [Point; 8] = [Point::ZERO; 8];
    for i in 0..n {
        let base_x = (i as f32) * 12.0;
        for (k, slot) in points.iter_mut().enumerate() {
            *slot = Point::new(base_x + (k as f32), (k as f32) * 4.0);
        }
        ctx.draw_path(&points, false, stroke);
    }
}

/// Capture N primitives by running an emit function once, then
/// stealing the populated `Vec<Primitive>`. The captured vec is
/// what the cached-replay path clones per iter.
fn capture(n: usize, emit: fn(&mut RenderContext, usize)) -> Vec<Primitive> {
    let mut ctx = RenderContext::with_capacity(n);
    emit(&mut ctx, n);
    let prims = ctx.primitives().to_vec();
    assert_eq!(
        prims.len(),
        n,
        "capture emitted {} primitives, expected {n}",
        prims.len()
    );
    prims
}

// ---------------------------------------------------------------------------
// Benches
// ---------------------------------------------------------------------------

fn bench_boundary_cache(c: &mut Criterion) {
    let mut group = c.benchmark_group("boundary_cache");

    for &n in NS.iter() {
        // Lines
        group.bench_with_input(BenchmarkId::new("line/fresh", n), &n, |b, &n| {
            iter_custom_tracked(b, &format!("boundary_cache/line/fresh/{n}"), || {
                let mut ctx = RenderContext::with_capacity(n);
                emit_lines_fresh(&mut ctx, n);
                black_box(ctx)
            });
        });
        group.bench_with_input(BenchmarkId::new("line/cached", n), &n, |b, &n| {
            let cached = capture(n, emit_lines_fresh);
            let id = ElementId::new();
            let capture_id = BoundaryCaptureId::next();
            iter_custom_tracked(b, &format!("boundary_cache/line/cached/{n}"), || {
                let mut ctx = RenderContext::with_capacity(n);
                ctx.with_repaint_boundary(id, capture_id, true, |inner| {
                    for p in &cached {
                        inner.add(p.clone());
                    }
                });
                black_box(ctx)
            });
        });

        // Filled rects
        group.bench_with_input(BenchmarkId::new("rect/fresh", n), &n, |b, &n| {
            iter_custom_tracked(b, &format!("boundary_cache/rect/fresh/{n}"), || {
                let mut ctx = RenderContext::with_capacity(n);
                emit_rects_fresh(&mut ctx, n);
                black_box(ctx)
            });
        });
        group.bench_with_input(BenchmarkId::new("rect/cached", n), &n, |b, &n| {
            let cached = capture(n, emit_rects_fresh);
            let id = ElementId::new();
            let capture_id = BoundaryCaptureId::next();
            iter_custom_tracked(b, &format!("boundary_cache/rect/cached/{n}"), || {
                let mut ctx = RenderContext::with_capacity(n);
                ctx.with_repaint_boundary(id, capture_id, true, |inner| {
                    for p in &cached {
                        inner.add(p.clone());
                    }
                });
                black_box(ctx)
            });
        });

        // 8-point paths
        group.bench_with_input(BenchmarkId::new("path_8pt/fresh", n), &n, |b, &n| {
            iter_custom_tracked(b, &format!("boundary_cache/path_8pt/fresh/{n}"), || {
                let mut ctx = RenderContext::with_capacity(n);
                emit_paths_fresh(&mut ctx, n);
                black_box(ctx)
            });
        });
        group.bench_with_input(BenchmarkId::new("path_8pt/cached", n), &n, |b, &n| {
            let cached = capture(n, emit_paths_fresh);
            let id = ElementId::new();
            let capture_id = BoundaryCaptureId::next();
            iter_custom_tracked(b, &format!("boundary_cache/path_8pt/cached/{n}"), || {
                let mut ctx = RenderContext::with_capacity(n);
                ctx.with_repaint_boundary(id, capture_id, true, |inner| {
                    for p in &cached {
                        inner.add(p.clone());
                    }
                });
                black_box(ctx)
            });
        });
    }

    group.finish();
}

criterion_group!(benches, bench_boundary_cache);
criterion_main!(benches);
