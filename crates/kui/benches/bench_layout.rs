//! Layout-subsystem benchmarks.
//!
//! Carved out of the original monolithic `reconciliation.rs` plus new
//! Flex / Grid / shrink scenarios that the reconciler benches did not
//! cover.

use std::borrow::Cow;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use kui::alloc_counter::SystemCountingAllocator;
use kui::animation::Transaction;
use kui::component::layout::{Grid, GridArea, Track};
use kui::component::{BuildContext, Flex, HStack, LayoutCtx, VStack, VisualModifiers};
use kui::composites::reactive_text;
use kui::layout::{BoxConstraints, LayoutOwner, Length, Size};
use kui::state::Observable;
use kui::style::Color;
use kui::{
    Element, ForEach, LayoutModifiers, Reactive, ReactiveContext, RectView, View, ViewFactory,
};

mod common;
use common::{build_view_container, iter_custom_tracked, nest_vstack};

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

/// Layout cache hit vs miss on a small `VStack`.
fn bench_layout_cache(c: &mut Criterion) {
    let mut group = c.benchmark_group("layout_cache");

    group.bench_function("hit", |b| {
        let env = kui::Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = VStack::new((
            RectView::new().size(100.0, 50.0),
            RectView::new().size(100.0, 50.0),
            RectView::new().size(100.0, 50.0),
        ));
        let mut element = view.build(&mut build_ctx);
        let proposal = BoxConstraints::tight(Size::new(200.0, 300.0));

        element.layout(proposal, &mut layout_ctx);

        b.iter(|| element.layout(proposal, &mut layout_ctx));
    });

    group.bench_function("miss", |b| {
        let env = kui::Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = VStack::new((
            RectView::new().size(100.0, 50.0),
            RectView::new().size(100.0, 50.0),
            RectView::new().size(100.0, 50.0),
        ));
        let mut element = view.build(&mut build_ctx);

        let mut width = 200.0;

        b.iter(|| {
            width += 0.1;
            let proposal = BoxConstraints::tight(Size::new(width, 300.0));
            element.layout(proposal, &mut layout_ctx)
        });
    });

    group.finish();
}

/// Nested-container layout cost.
fn bench_nested_layout(c: &mut Criterion) {
    let mut group = c.benchmark_group("nested_layout");

    for depth in [2, 4, 8] {
        group.bench_with_input(BenchmarkId::new("depth", depth), &depth, |b, &depth| {
            let env = kui::Environment::new();
            let mut build_ctx = BuildContext::new(&env);
            let mut owner = LayoutOwner::new();
            let transaction = Transaction::default();
            let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

            let items: Vec<u32> = (0..depth).collect();
            let view = ForEach::new(
                items,
                |&id| id,
                |&id| {
                    HStack::new((
                        RectView::new().size(30.0, 20.0 + id as f32),
                        RectView::new().size(30.0, 20.0),
                        RectView::new().size(30.0, 20.0),
                    ))
                },
            );
            let mut element = view.build(&mut build_ctx);
            let proposal = BoxConstraints::tight(Size::new(400.0, 400.0));

            b.iter(|| element.layout(proposal, &mut layout_ctx));
        });
    }

    group.finish();
}

/// Frame steady-state — layout half of the pair (reconcile half stays in
/// `bench_reconcile.rs`). Group name kept stable so the baseline keys
/// `frame_steady_state/layout_unchanged_vstack` survive the file split.
fn bench_frame_steady_state(c: &mut Criterion) {
    let mut group = c.benchmark_group("frame_steady_state");

    group.bench_function("layout_unchanged_vstack", |b| {
        let env = kui::Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let view = VStack::new((
            RectView::new().size(100.0, 50.0),
            RectView::new().size(100.0, 50.0),
            RectView::new().size(100.0, 50.0),
        ));
        let mut element = view.build(&mut build_ctx);
        let proposal = BoxConstraints::tight(Size::new(200.0, 300.0));
        element.layout(proposal, &mut layout_ctx);

        iter_custom_tracked(b, "frame_steady_state/layout_unchanged_vstack", || {
            element.layout(proposal, &mut layout_ctx)
        });
    });

    // `stable_chart_base` — exercises the precondition for the ADR-002
    // boundary raster cache: a `.repaint_boundary()`-wrapped chart-shaped
    // subtree (~200 rects: 50 horizontal grid lines + 50 vertical grid
    // lines + 100 candle bodies) that stays layout-stable across many
    // frames. In the renderer this would promote to a single
    // `DrawBatch::RasterCacheComposite` after 3 consecutive cache hits;
    // here we measure the layout half — steady-state cost when nothing
    // changes — so future regressions to the "stable scene fast path"
    // surface in perfcheck. Zero allocs is the alloc-budget target.
    group.bench_function("layout_stable_chart_base", |b| {
        let env = kui::Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // 200 children: a chart-shaped grid+candles fixture. Each child
        // is a fixed-size RectView so the layout pass is deterministic
        // and the children's natural sizes are cheap to query.
        let items: Vec<u32> = (0..200).collect();
        let view = ForEach::new(
            items,
            |&id| id,
            |&id| {
                // Alternate between three "row types" to simulate a
                // real chart's gridline / candle / axis-tick mix
                // without depending on actual chart-domain types.
                match id % 4 {
                    0 => RectView::new().fill(Color::WHITE).size(800.0, 1.0),
                    1 => RectView::new().fill(Color::BLACK).size(1.0, 600.0),
                    2 => RectView::new().fill(Color::WHITE).size(6.0, 40.0),
                    _ => RectView::new().fill(Color::BLACK).size(6.0, 24.0),
                }
            },
        )
        .repaint_boundary();

        let mut element = view.build(&mut build_ctx);
        let proposal = BoxConstraints::tight(Size::new(800.0, 600.0));
        // Warm up: prime the layout cache.
        element.layout(proposal, &mut layout_ctx);

        iter_custom_tracked(b, "frame_steady_state/layout_stable_chart_base", || {
            element.layout(proposal, &mut layout_ctx)
        });
    });

    group.finish();
}

/// Dirty-path layout: toggle container size every iter to force the
/// real layout body inside `ViewContainer::layout`. Same scenario as the
/// pre-split version; the alloc counter is the gate for hot-path scratch
/// reuse on the layout dirty path.
fn bench_layout_dirty_path(c: &mut Criterion) {
    let mut group = c.benchmark_group("layout_dirty_path");

    group.bench_function("vstack_depth_5", |b| {
        let view_factory: ViewFactory = Box::new(|| {
            nest_vstack(
                5,
                Box::new(RectView::new().fill(Color::RED).size(80.0, 24.0)),
            )
        });
        let (_runtime, mut container) = build_view_container(view_factory, Size::new(800.0, 600.0));

        let size_a = Size::new(800.0, 600.0);
        let size_b = Size::new(800.5, 600.0);
        let mut toggle = false;

        iter_custom_tracked(b, "layout_dirty_path/vstack_depth_5", || {
            toggle = !toggle;
            container.resize(if toggle { size_b } else { size_a });
            container.layout()
        });
    });

    group.finish();
}

/// `Flex` layout — exercises the CSS-like flex layout algorithm with
/// uniform children. Measures both no-shrink (parent fits) and a
/// shrink-required case where the parent is undersized and each child
/// participates in main-axis shrinking.
fn bench_flex_layout(c: &mut Criterion) {
    let mut group = c.benchmark_group("flex_layout");

    group.bench_function("row_10_fits", |b| {
        let env = kui::Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // 10 children, each 40px wide on a 480px row → plenty of room.
        let view = Flex::row((
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
        ))
        .gap(8.0);
        let mut element = view.build(&mut build_ctx);
        let proposal = BoxConstraints::tight(Size::new(480.0, 24.0));

        b.iter(|| element.layout(proposal, &mut layout_ctx));
    });

    group.bench_function("row_10_shrink", |b| {
        let env = kui::Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // Same 10 children, but only 200px of row width — forces shrink
        // distribution across every child.
        let view = Flex::row((
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
            RectView::new().size(40.0, 24.0),
        ))
        .gap(8.0);
        let mut element = view.build(&mut build_ctx);
        let proposal = BoxConstraints::tight(Size::new(200.0, 24.0));

        b.iter(|| element.layout(proposal, &mut layout_ctx));
    });

    group.finish();
}

/// Stack-flex shrink — VStack/HStack containing a `.flex_shrink`-marked
/// child that contracts when the parent's main-axis proposal undersizes
/// the children's natural sizes.
fn bench_stack_flex_shrink(c: &mut Criterion) {
    let mut group = c.benchmark_group("stack_flex_shrink");

    group.bench_function("hstack_one_shrinks", |b| {
        let env = kui::Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // Two rigid 60px siblings + one shrinkable 400px-natural sibling.
        // Parent only has 300px — the flex child takes the slack.
        let view = HStack::new((
            RectView::new().size(60.0, 24.0),
            RectView::new()
                .size(400.0, 24.0)
                .flex(1.0, 1.0, Length::Px(0.0)),
            RectView::new().size(60.0, 24.0),
        ));
        let mut element = view.build(&mut build_ctx);
        let proposal = BoxConstraints::tight(Size::new(300.0, 24.0));

        b.iter(|| element.layout(proposal, &mut layout_ctx));
    });

    group.finish();
}

/// `Grid` layout — fixed track template + auto-placed children.
/// Exercises CSS-grid track sizing, area resolution, and child placement.
fn bench_grid_layout(c: &mut Criterion) {
    let mut group = c.benchmark_group("grid_layout");

    group.bench_function("fixed_3x3", |b| {
        let env = kui::Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut grid = Grid::new()
            .columns([
                Track::Fixed(100.0),
                Track::Fixed(100.0),
                Track::Fixed(100.0),
            ])
            .rows([Track::Fixed(60.0), Track::Fixed(60.0), Track::Fixed(60.0)])
            .gap(8.0);
        for row in 0..3 {
            for col in 0..3 {
                grid = grid.item(RectView::new().size(80.0, 40.0), GridArea::at(row, col));
            }
        }
        let mut element = grid.build(&mut build_ctx);
        let proposal = BoxConstraints::tight(Size::new(400.0, 220.0));

        b.iter(|| element.layout(proposal, &mut layout_ctx));
    });

    group.bench_function("fr_tracks_auto_flow_50", |b| {
        let env = kui::Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // 5-column grid with Fr-weighted tracks, 50 auto-placed children.
        let mut grid = Grid::new().columns([Track::Fr(1.0); 5]).gap(4.0);
        for _ in 0..50 {
            grid = grid.item(RectView::new().size(40.0, 30.0), GridArea::auto());
        }
        let mut element = grid.build(&mut build_ctx);
        let proposal = BoxConstraints::tight(Size::new(600.0, 400.0));

        b.iter(|| element.layout(proposal, &mut layout_ctx));
    });

    group.finish();
}

/// B6 sparse cache versioning — Stack spacing-only fast path.
///
/// VStack with 10 children where only `.spacing()` changes between
/// iters. The cache-version split (`child_sizes_version` vs
/// `spacing_version`) means the layout pass should skip
/// `measure_natural_sizes` + `grow_priority_children` +
/// `apply_flex_item_styles` + `cross_axis_adjustments` and derive
/// the new total from `sum(child_sizes) + new_spacing`. A regression
/// that re-engages the full layout body would surface as a
/// wall-time / alloc-budget bump on this bench.
fn bench_cache_versioning(c: &mut Criterion) {
    let mut group = c.benchmark_group("cache_versioning");

    group.bench_function("stack_spacing_only_rebuild", |b| {
        let spacing = Observable::new(8.0_f32);
        let factory_spacing = spacing.clone();

        let view_factory: ViewFactory = Box::new(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let s = ctx.read(&factory_spacing);
                VStack::new((
                    RectView::new().fill(Color::RED).size(80.0, 24.0),
                    RectView::new().fill(Color::BLUE).size(80.0, 24.0),
                    RectView::new().fill(Color::WHITE).size(80.0, 24.0),
                    RectView::new().fill(Color::BLACK).size(80.0, 24.0),
                    RectView::new().fill(Color::RED).size(80.0, 24.0),
                    RectView::new().fill(Color::BLUE).size(80.0, 24.0),
                    RectView::new().fill(Color::WHITE).size(80.0, 24.0),
                    RectView::new().fill(Color::BLACK).size(80.0, 24.0),
                    RectView::new().fill(Color::RED).size(80.0, 24.0),
                    RectView::new().fill(Color::BLUE).size(80.0, 24.0),
                ))
                .spacing(s)
            }))
        });
        let (_runtime, mut container) = build_view_container(view_factory, Size::new(400.0, 400.0));

        let spacings = [8.0_f32, 16.0_f32];
        let mut tick: usize = 0;

        iter_custom_tracked(b, "cache_versioning/stack_spacing_only_rebuild", || {
            let next = spacings[tick & 1];
            tick = tick.wrapping_add(1);
            spacing.set(next);
            container.rebuild();
            container.layout()
        });
    });

    group.finish();
}

/// Width-stable churn value for frame `i`: `100.00`..`999.00`, always 6
/// chars (fits the slot's `999.99` candidate) and distinct frame-to-frame
/// so each `Observable::set` actually dirties the reactive leaf.
fn churn_price(i: u64) -> f32 {
    100.0 + (i % 900) as f32
}

/// Build a dashboard-shaped tree whose only volatile element is a single
/// width-stable OHLC-style readout, driven by `price`. Mirrors the real
/// client-terminal pattern: a narrow reactive scope reads an `Observable`
/// (like the OHLC overlay on `store.ohlc_readout`), and the value is
/// rendered inside a `stable_text_slot` that reserves a fixed candidate
/// width (`999.99`) — so the number can change every frame WITHOUT the
/// laid-out geometry changing. Setting `price` dirties ONLY this leaf
/// (the per-child dirty-skip protects the 60 static siblings).
fn churn_factory(price: kui::state::Observable<f32>) -> ViewFactory {
    use std::borrow::Cow;

    use kui::component::primitives::TextView;
    use kui::composites::stable_text_slot;
    use kui::style::TextStyle;

    Box::new(move || {
        let price = price.clone();
        // ~60 static rows stand in for the rest of a dashboard so the
        // full-tree layout traversal + spatial walk have realistic breadth.
        let rows: Vec<u32> = (0..60).collect();
        Box::new(VStack::new((
            ForEach::new(
                rows,
                |&i| i,
                |&_i| RectView::new().fill(Color::WHITE).size(120.0, 8.0),
            ),
            Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let v = ctx.read(&price);
                HStack::new((
                    TextView::new("C").font_size(11.0),
                    stable_text_slot(
                        TextView::new(format!("{v:.2}")).font_size(11.0),
                        TextStyle::new().font_size(11.0),
                    )
                    .candidates(vec![Cow::Borrowed("999.99")]),
                ))
            }),
        )))
    })
}

/// Build a dashboard-shaped tree whose volatile element is a `ReactiveText`
/// driven by a paint-only `Observable`. Setting `price` marks the reactive
/// leaf as `needs_paint` only — no rebuild, no layout, no structural churn.
/// The 60 static siblings and the `HStack` wrapper remain layout-stable.
fn paint_only_factory(price: Observable<f32>) -> ViewFactory {
    Box::new(move || {
        let price = price.clone();
        let rows: Vec<u32> = (0..60).collect();
        Box::new(VStack::new((
            ForEach::new(
                rows,
                |&i| i,
                |&_i| RectView::new().fill(Color::WHITE).size(120.0, 8.0),
            ),
            HStack::new((reactive_text(price, |v: &f32| format!("{v:.2}"))
                .candidates(vec![Cow::Borrowed("999.99")]),)),
        )))
    })
}

/// Size-neutral text churn — the OHLC/timer pattern. Proves the ADR-021
/// gap: a content-only update to a width-stable text slot still forces a
/// full `ViewContainer::layout` pass (layout-cache miss on the spine +
/// spatial-index rebuild) even though no geometry changed. The `static`
/// floor never sets the observable, so `rebuild()` and `layout()` both
/// early-out — the gap between the two is exactly the wasted layout work
/// the fix targets.
///
/// The `paint_only` arm uses `ReactiveText` instead of a rebuild scope plus
/// `stable_text_slot`
/// to demonstrate that a paint-only subscription is layout-neutral: 0
/// layout-cache misses/frame, 0 spatial rebuilds/frame, wall-time ≈ `static`.
fn bench_text_churn(c: &mut Criterion) {
    use std::time::Instant;

    use kui::component::layout::cache::{cache_hit_count, cache_miss_count, reset_cache_stats};

    let mut group = c.benchmark_group("text_churn");

    // ---- static + stable_slot_churn arms (existing loop) ----
    for (name, change_text) in [("static", false), ("stable_slot_churn", true)] {
        // Deterministic mechanism readout (own container, fixed frame
        // count) so the per-frame layout-cache-miss / spatial-rebuild
        // numbers are exact and printed exactly once per variant.
        {
            let price = Observable::new(100.0_f32);
            let (_runtime, mut container) =
                build_view_container(churn_factory(price.clone()), Size::new(900.0, 700.0));
            reset_cache_stats();
            // NB: spatial-index rebuild count is NOT read here — its accessor
            // is `#[cfg(any(test, feature = "test-introspection"))]` and benches
            // build without that feature under `cargo perfcheck`. The
            // 0-spatial-rebuild invariant is covered by the kui lib test
            // `composites::reactive_text::tests::value_change_does_not_trigger_layout_or_spatial_rebuild`.
            let struct0 = container.reconciler().structural_version();
            let content0 = container.reconciler().content_version();
            const N: u64 = 500;
            let t0 = Instant::now();
            for i in 0..N {
                if change_text {
                    price.set(churn_price(i + 1));
                }
                container.rebuild();
                container.layout();
            }
            let per_frame_us = t0.elapsed().as_secs_f64() * 1e6 / N as f64;
            let miss = cache_miss_count();
            let hit = cache_hit_count();
            let dstruct = container.reconciler().structural_version() - struct0;
            let dcontent = container.reconciler().content_version() - content0;
            eprintln!(
                "[diag] text_churn/{name}: {per_frame_us:.1} us/frame (rebuild+layout) | \
                 layout_cache {miss} miss + {hit} hit ({:.1} miss/frame) | \
                 structural_version +{dstruct} ({:.2}/frame) | \
                 content_version +{dcontent} ({:.2}/frame)",
                miss as f64 / N as f64,
                dstruct as f64 / N as f64,
                dcontent as f64 / N as f64,
            );
        }

        // Criterion wall-time + alloc baseline (perfcheck-tracked).
        group.bench_function(name, |b| {
            let price = Observable::new(100.0_f32);
            let (_runtime, mut container) =
                build_view_container(churn_factory(price.clone()), Size::new(900.0, 700.0));
            let mut i = 0u64;
            iter_custom_tracked(b, &format!("text_churn/{name}"), || {
                i += 1;
                if change_text {
                    price.set(churn_price(i));
                }
                container.rebuild();
                container.layout()
            });
        });
    }

    // ---- paint_only arm — ReactiveText, layout-neutral ----
    {
        let price = Observable::new(100.0_f32);
        let (_runtime, mut container) =
            build_view_container(paint_only_factory(price.clone()), Size::new(900.0, 700.0));
        reset_cache_stats();
        // See the note in the loop above: the spatial-rebuild accessor is
        // test/test-introspection-gated and unavailable to perfcheck's bench
        // build; the 0-spatial invariant lives in the reactive_text lib test.
        let struct0 = container.reconciler().structural_version();
        let content0 = container.reconciler().content_version();
        const N: u64 = 500;
        let t0 = Instant::now();
        for i in 0..N {
            price.set(churn_price(i + 1));
            container.rebuild();
            container.layout();
        }
        let per_frame_us = t0.elapsed().as_secs_f64() * 1e6 / N as f64;
        let miss = cache_miss_count();
        let hit = cache_hit_count();
        let dstruct = container.reconciler().structural_version() - struct0;
        let dcontent = container.reconciler().content_version() - content0;
        eprintln!(
            "[diag] text_churn/paint_only: {per_frame_us:.1} us/frame (rebuild+layout) | \
             layout_cache {miss} miss + {hit} hit ({:.1} miss/frame) | \
             structural_version +{dstruct} ({:.2}/frame) | \
             content_version +{dcontent} ({:.2}/frame)",
            miss as f64 / N as f64,
            dstruct as f64 / N as f64,
            dcontent as f64 / N as f64,
        );
    }

    group.bench_function("paint_only", |b| {
        let price = Observable::new(100.0_f32);
        let (_runtime, mut container) =
            build_view_container(paint_only_factory(price.clone()), Size::new(900.0, 700.0));
        let mut i = 0u64;
        iter_custom_tracked(b, "text_churn/paint_only", || {
            i += 1;
            price.set(churn_price(i));
            container.rebuild();
            container.layout()
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_layout_cache,
    bench_nested_layout,
    bench_frame_steady_state,
    bench_layout_dirty_path,
    bench_flex_layout,
    bench_stack_flex_shrink,
    bench_grid_layout,
    bench_cache_versioning,
    bench_text_churn,
);

criterion_main!(benches);
