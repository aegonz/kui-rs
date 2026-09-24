//! Reconciliation-subsystem benchmarks.
//!
//! Run with: `cargo bench --package kui --bench bench_reconcile`
//!
//! Layout, event, and reactive-state benches live in sibling files
//! (`bench_layout.rs`, `bench_event.rs`, `bench_reactive.rs`). Each
//! `[[bench]]` target installs `SystemCountingAllocator` as its global
//! allocator so per-iter alloc counts are recorded alongside criterion
//! timing.

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use kui::alloc_counter::SystemCountingAllocator;
use kui::component::{BuildContext, Memo, RectView};
use kui::layout::Size;
use kui::reconciler::Reconciler;
use kui::style::Color;
use kui::{Environment, ForEach, View, ViewFactory};

mod common;
use common::{build_view_container, iter_custom_tracked, nest_vstack, test_mount_context};

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

/// Benchmark clean-tree root reconciliation for a 1000-element tree.
///
/// This should stay O(1) on the root dirty check when no dirty IDs are pending.
fn bench_clean_tree_reconcile(c: &mut Criterion) {
    let mut group = c.benchmark_group("clean_tree_reconcile");

    group.bench_function("1000_elements", |b| {
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut mount_ctx = test_mount_context();
        let mut reconciler = Reconciler::for_test_only();
        let items: Vec<u32> = (0..1000).collect();

        let view = ForEach::new(
            items.clone(),
            |&id| id,
            |&id| RectView::new().size(100.0, 20.0 + id as f32),
        );
        reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
        reconciler.clear_needs_layout();

        b.iter(|| {
            let view = ForEach::new(
                items.clone(),
                |&id| id,
                |&id| RectView::new().size(100.0, 20.0 + id as f32),
            );
            reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx)
        });
    });

    group.finish();
}

/// `VStack` rebuild scaling under varying child counts.
fn bench_vstack_rebuild(c: &mut Criterion) {
    let mut group = c.benchmark_group("vstack_rebuild");

    for n in [10, 50, 100, 500] {
        group.bench_with_input(BenchmarkId::new("children", n), &n, |b, &n| {
            let env = Environment::new();
            let mut ctx = BuildContext::new(&env);

            let children: Vec<u32> = (0..n).collect();

            let view = ForEach::new(
                children.clone(),
                |&id| id,
                |&id| {
                    RectView::new()
                        .fill(Color::RED)
                        .size(100.0, (id as f32).mul_add(0.1, 20.0))
                },
            );
            let mut element = view.build(&mut ctx);

            b.iter(|| {
                let new_view = ForEach::new(
                    children.clone(),
                    |&id| id,
                    |&id| {
                        RectView::new()
                            .fill(Color::RED)
                            .size(100.0, (id as f32).mul_add(0.1, 20.0))
                    },
                );
                new_view.rebuild(&mut element, &mut ctx)
            });
        });
    }

    group.finish();
}

/// `VStack` rebuild when one child changes — partial-rebuild path.
fn bench_vstack_partial_rebuild(c: &mut Criterion) {
    let mut group = c.benchmark_group("vstack_partial_rebuild");

    for n in [10, 50, 100, 500] {
        group.bench_with_input(BenchmarkId::new("children", n), &n, |b, &n| {
            let env = Environment::new();
            let mut ctx = BuildContext::new(&env);

            let children: Vec<u32> = (0..n).collect();

            let view = ForEach::new(
                children.clone(),
                |&id| id,
                |&id| {
                    RectView::new()
                        .fill(Color::RED)
                        .size(100.0, (id as f32).mul_add(0.1, 20.0))
                },
            );
            let mut element = view.build(&mut ctx);

            let mid = n / 2;
            let mut toggle = false;

            b.iter(|| {
                toggle = !toggle;
                let color = if toggle { Color::BLUE } else { Color::RED };

                let new_view = ForEach::new(
                    children.clone(),
                    |&id| id,
                    move |&id| {
                        let c = if id == mid { color } else { Color::RED };
                        RectView::new()
                            .fill(c)
                            .size(100.0, (id as f32).mul_add(0.1, 20.0))
                    },
                );
                new_view.rebuild(&mut element, &mut ctx)
            });
        });
    }

    group.finish();
}

/// Memo vs no-memo rebuild cost.
fn bench_memo_vs_no_memo(c: &mut Criterion) {
    let mut group = c.benchmark_group("memo");

    group.bench_function("without_memo", |b| {
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);

        let view = RectView::new().fill(Color::RED).size(100.0, 50.0);
        let mut element = view.build(&mut ctx);

        b.iter(|| {
            let same_view = RectView::new().fill(Color::RED).size(100.0, 50.0);
            same_view.rebuild(&mut element, &mut ctx)
        });
    });

    group.bench_function("with_memo", |b| {
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);

        let view = Memo::new(RectView::new().fill(Color::RED).size(100.0, 50.0));
        let mut element = view.build(&mut ctx);

        b.iter(|| {
            let same_view = Memo::new(RectView::new().fill(Color::RED).size(100.0, 50.0));
            same_view.rebuild(&mut element, &mut ctx)
        });
    });

    group.bench_function("with_memo_changed", |b| {
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);

        let view = Memo::new(RectView::new().fill(Color::RED).size(100.0, 50.0));
        let mut element = view.build(&mut ctx);

        let mut toggle = false;

        b.iter(|| {
            toggle = !toggle;
            let new_view = Memo::new(
                RectView::new()
                    .fill(if toggle { Color::BLUE } else { Color::RED })
                    .size(100.0, 50.0),
            );
            new_view.rebuild(&mut element, &mut ctx)
        });
    });

    group.finish();
}

/// `ForEach` reordering & churn.
fn bench_for_each_reorder(c: &mut Criterion) {
    let mut group = c.benchmark_group("for_each_reorder");

    for n in [10, 50, 100] {
        group.bench_with_input(BenchmarkId::new("stable", n), &n, |b, &n| {
            let env = Environment::new();
            let mut ctx = BuildContext::new(&env);

            let items: Vec<u32> = (0..n).collect();
            let view = ForEach::new(
                items.clone(),
                |&id| id,
                |&id| RectView::new().size(100.0, 20.0 + id as f32),
            );
            let mut element = view.build(&mut ctx);

            b.iter(|| {
                let new_view = ForEach::new(
                    items.clone(),
                    |&id| id,
                    |&id| RectView::new().size(100.0, 20.0 + id as f32),
                );
                new_view.rebuild(&mut element, &mut ctx)
            });
        });

        group.bench_with_input(BenchmarkId::new("reverse", n), &n, |b, &n| {
            let env = Environment::new();
            let mut ctx = BuildContext::new(&env);

            let items: Vec<u32> = (0..n).collect();
            let view = ForEach::new(
                items,
                |&id| id,
                |&id| RectView::new().size(100.0, 20.0 + id as f32),
            );
            let mut element = view.build(&mut ctx);

            let mut forward = true;

            b.iter(|| {
                forward = !forward;
                let order: Vec<u32> = if forward {
                    (0..n).collect()
                } else {
                    (0..n).rev().collect()
                };
                let new_view = ForEach::new(
                    order,
                    |&id| id,
                    |&id| RectView::new().size(100.0, 20.0 + id as f32),
                );
                new_view.rebuild(&mut element, &mut ctx)
            });
        });

        group.bench_with_input(BenchmarkId::new("churn_10pct", n), &n, |b, &n| {
            let env = Environment::new();
            let mut ctx = BuildContext::new(&env);

            let items: Vec<u32> = (0..n).collect();
            let view = ForEach::new(
                items,
                |&id| id,
                |&id| RectView::new().size(100.0, 20.0 + id as f32),
            );
            let mut element = view.build(&mut ctx);

            let churn = (n / 10).max(1);
            let mut iteration = 0u32;

            b.iter(|| {
                iteration += 1;
                let start = iteration * churn;
                let items: Vec<u32> = (start..(start + n)).collect();
                let new_view = ForEach::new(
                    items,
                    |&id| id,
                    |&id| RectView::new().size(100.0, 20.0 + id as f32),
                );
                new_view.rebuild(&mut element, &mut ctx)
            });
        });
    }

    group.finish();
}

/// Steady-state frame budget — reconciler half of the pair (layout half
/// lives in `bench_layout.rs`). Group name kept stable so the baseline key
/// `frame_steady_state/reconcile_unchanged_1000` survives the file split.
fn bench_frame_steady_state(c: &mut Criterion) {
    let mut group = c.benchmark_group("frame_steady_state");

    group.bench_function("reconcile_unchanged_1000", |b| {
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut mount_ctx = test_mount_context();
        let mut reconciler = Reconciler::for_test_only();
        let items: Vec<u32> = (0..1000).collect();

        let prime = ForEach::new(
            items.clone(),
            |&id| id,
            |&id| RectView::new().size(100.0, 20.0 + id as f32),
        );
        reconciler.reconcile(&prime, &mut build_ctx, &mut mount_ctx);
        reconciler.clear_needs_layout();

        // Build the view ONCE outside the per-iter loop — `reconcile` takes
        // `&view`, so reusing the same instance keeps the per-iter alloc
        // count at the steady-state target (0). Using
        // `iter_custom_tracked` here would clone `items` per iter.
        let view = ForEach::new(
            items,
            |&id| id,
            |&id| RectView::new().size(100.0, 20.0 + id as f32),
        );

        iter_custom_tracked(b, "frame_steady_state/reconcile_unchanged_1000", || {
            reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx)
        });
    });

    group.finish();
}

/// Keyed list churn — shifts the keyed-window forward by `churn` slots
/// each iter so the reconciler adds `churn` new keys and removes `churn`
/// old keys (the `KeyedList::reconcile_views` scratch-vec hot path).
fn bench_keyed_list_churn(c: &mut Criterion) {
    let mut group = c.benchmark_group("keyed_list_churn");

    for n in [50_u32, 100_u32] {
        group.bench_with_input(BenchmarkId::new("window", n), &n, |b, &n| {
            let env = Environment::new();
            let mut ctx = BuildContext::new(&env);

            let initial: Vec<u32> = (0..n).collect();
            let view = ForEach::new(
                initial,
                |&id| id,
                |&id| RectView::new().size(100.0, 20.0 + id as f32),
            );
            let mut element = view.build(&mut ctx);

            let churn = (n / 10).max(1);
            let mut iteration: u32 = 0;

            iter_custom_tracked(b, &format!("keyed_list_churn/window/{n}"), || {
                iteration = iteration.wrapping_add(1);
                let start_id = iteration.wrapping_mul(churn);
                let items: Vec<u32> = (start_id..start_id.wrapping_add(n)).collect();
                let new_view = ForEach::new(
                    items,
                    |&id| id,
                    |&id| RectView::new().size(100.0, 20.0 + id as f32),
                );
                new_view.rebuild(&mut element, &mut ctx)
            });
        });
    }

    group.finish();
}

/// Steady-state render budget — verifies `RenderContext` scratch capacity.
///
/// Builds a 5-deep nested `VStack` `ViewContainer` once, warms the render
/// path, then repeatedly calls `container.render()`. The
/// `RenderContext::clear` highwater pattern is supposed to retain all
/// scratch buffer capacities across frames, so this group should report
/// **0 allocs/iter** in steady state. (Lives here until the render
/// subsystem grows its own dedicated bench file.)
fn bench_render_steady_state(c: &mut Criterion) {
    let mut group = c.benchmark_group("render_steady_state");

    group.bench_function("vstack_depth_5", |b| {
        let view_factory: ViewFactory = Box::new(|| {
            nest_vstack(
                5,
                Box::new(RectView::new().fill(Color::RED).size(80.0, 24.0)),
            )
        });
        let (_runtime, mut container) = build_view_container(view_factory, Size::new(800.0, 600.0));
        for _ in 0..4 {
            container.render();
        }

        iter_custom_tracked(b, "render_steady_state/vstack_depth_5", || {
            container.render();
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_clean_tree_reconcile,
    bench_vstack_rebuild,
    bench_vstack_partial_rebuild,
    bench_memo_vs_no_memo,
    bench_for_each_reorder,
    bench_frame_steady_state,
    bench_keyed_list_churn,
    bench_render_steady_state,
);

criterion_main!(benches);
