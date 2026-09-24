//! Reactive-state subsystem benchmarks.
//!
//! Carved out of the original monolithic `reconciliation.rs` (the
//! `arc_clone_churn` group), plus new microbenches that drive the
//! retained `Binding` / `Observable` write paths directly through their
//! public API surface (`ReactiveContext::state`, `Binding::set`,
//! `Observable::set`, `Observable::subscribe_changes`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use kui::alloc_counter::SystemCountingAllocator;
use kui::component::{AnyView, Empty, VStack};
use kui::composites::reactive_text;
use kui::layout::Size;
use kui::reactive::diagnostics::{GraphDiagnosticsCapture, GraphDiagnosticsSnapshot, capture};
use kui::style::Color;
use kui::{
    Binding, DirtyRegistry, DynView, ElementId, Observable, Reactive, ReactiveContext, RectView,
    StateStorage, ViewContainer, ViewFactory,
};
use parking_lot::RwLock;
use tokio::sync::mpsc;

mod common;
use common::{build_view_container, iter_custom_tracked};

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

/// Per-frame `Arc::clone` churn — isolates the layout dirty-toggle cost on
/// a trivial leaf so wall-time is dominated by per-frame allocator/Arc
/// traffic inside `ViewContainer::layout` rather than layout itself.
fn bench_arc_clone_churn(c: &mut Criterion) {
    let mut group = c.benchmark_group("arc_clone_churn");

    group.bench_function("trivial_rect", |b| {
        let view_factory: ViewFactory =
            Box::new(|| Box::new(RectView::new().fill(Color::RED).size(100.0, 50.0)));
        let (_runtime, mut container) = build_view_container(view_factory, Size::new(400.0, 400.0));

        let size_a = Size::new(400.0, 400.0);
        let size_b = Size::new(400.5, 400.0);
        let mut toggle = false;

        iter_custom_tracked(b, "arc_clone_churn/trivial_rect", || {
            toggle = !toggle;
            container.resize(if toggle { size_b } else { size_a });
            container.layout()
        });
    });

    group.finish();
}

/// Mount one scope-owned binding with `reader_count` exact reader scopes.
fn binding_setup(reader_count: usize) -> (tokio::runtime::Runtime, ViewContainer, Binding<i32>) {
    let captured = Arc::new(Mutex::new(None::<Binding<i32>>));
    let captured_for_scope = Arc::clone(&captured);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let binding = ctx.state(0, || 0_i32);
            *captured_for_scope.lock().expect("binding slot poisoned") = Some(binding.clone());
            let readers: Vec<Box<dyn AnyView>> = (0..reader_count)
                .map(|_| {
                    let binding = binding.clone();
                    Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                        let _ = ctx.read(&binding);
                        Empty
                    })) as Box<dyn AnyView>
                })
                .collect();
            VStack::new(readers)
        }))
    });
    let (runtime, container) = build_view_container(view_factory, Size::new(400.0, 400.0));
    let binding = captured
        .lock()
        .expect("binding slot poisoned")
        .clone()
        .expect("owner scope captured its binding");
    (runtime, container, binding)
}

/// Scope-owned `Binding::set` cost under N exact reader scopes.
///
/// Drives the hard-cut retained binding API directly. The cost is dominated by
/// exact dependency fanout into `DirtyRegistry::mark_dirty`.
fn bench_binding_update(c: &mut Criterion) {
    let mut group = c.benchmark_group("binding_update");

    for n in [0_usize, 10, 50] {
        group.bench_with_input(BenchmarkId::new("readers", n), &n, |b, &n| {
            let (_runtime, container, binding) = binding_setup(n);
            let registry = container.dirty_registry();

            let mut counter: i32 = 0;
            iter_custom_tracked(b, &format!("binding_update/readers/{n}"), || {
                counter = counter.wrapping_add(1);
                binding.set(counter);
                registry.clear();
            });
        });
    }

    group.finish();
}

/// Mount one real exact dependency route for `obs` and keep its retained
/// element tree alive for the benchmark loop.
fn subscribe_one_element(
    obs: &Observable<i32>,
    paint_only: bool,
) -> (tokio::runtime::Runtime, ViewContainer) {
    let source = obs.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let view: Box<dyn AnyView> = if paint_only {
            Box::new(reactive_text(source, |value: &i32| value.to_string()))
        } else {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let _ = ctx.read(&source);
                Empty
            }))
        };
        Box::new(DynView::new(view))
    });
    build_view_container(view_factory, Size::new(100.0, 50.0))
}

/// `Observable::set` write-path cost, zero fanout vs one routed
/// subscriber.
///
/// `unbound` measures the bare `RwLock::write` + equality-check +
/// notify-no-op path. The `bound_*` benches add one real subscriber
/// route and pair every `set` with a registry `clear()` so each
/// iteration pays the fresh clean→dirty mark — the once-per-frame
/// cost production pays, since the frame loop drains the registry
/// before the next mark lands. The companion `observable_listeners`
/// group adds N `Observable::subscribe_changes` callbacks to measure
/// listener dispatch.
fn bench_observable_set(c: &mut Criterion) {
    let mut group = c.benchmark_group("observable_set");

    group.bench_function("unbound", |b| {
        let obs: Observable<i32> = Observable::new(0);
        let mut counter: i32 = 0;
        iter_custom_tracked(b, "observable_set/unbound", || {
            counter = counter.wrapping_add(1);
            obs.set(counter);
        });
    });

    // One routed subscriber: every `set` walks the subscriber map and
    // lands one `mark_dirty` in the registry. The paired `clear()`
    // resets the registry so the next iteration is again a clean→dirty
    // insert — without it, only iteration 1 would mark and the loop
    // would pin the warm already-dirty dedup path instead. `clear()`
    // (capacity-retaining) rather than `drain()` (`mem::take`) keeps
    // the loop free of per-iter allocator traffic, so the alloc budget
    // stays a pure mark-path signal; its constant lock cost is common
    // to both bound benches, keeping their comparison apples-to-apples.
    group.bench_function("bound_one_subscriber", |b| {
        let obs: Observable<i32> = Observable::new(0);
        let (_runtime, container) = subscribe_one_element(&obs, false);
        let registry = container.dirty_registry();

        let mut counter: i32 = 0;
        iter_custom_tracked(b, "observable_set/bound_one_subscriber", || {
            counter = counter.wrapping_add(1);
            obs.set(counter);
            registry.clear();
        });
    });

    // B8 paint-only fast path. Same set + clear() shape as
    // `bound_one_subscriber`, but `reactive_text` registers its exact
    // dependency edge as `DirtyKind::Paint`, so every `obs.set` routes through
    // `mark_paint_only` (rebuild-set subsumption read + paint-set
    // insert) instead of `mark_dirty` (transaction capture +
    // rebuild-set insert). Pinning both benches in the same group
    // lets baseline.json show the rebuild vs paint-only mark cost
    // side by side, and a future regression that makes Paint-kind
    // accidentally re-enter the Rebuild path surfaces here as
    // wall-time / alloc-budget drift. (That paint-only marks skip
    // the rebuild/layout passes downstream is reconcile-side
    // behavior, pinned by the container's per-frame walk-gate
    // tests, not by this mark-side microbench.)
    group.bench_function("bound_paint_only", |b| {
        let obs: Observable<i32> = Observable::new(0);
        let (_runtime, container) = subscribe_one_element(&obs, true);
        let registry = container.dirty_registry();

        let mut counter: i32 = 0;
        iter_custom_tracked(b, "observable_set/bound_paint_only", || {
            counter = counter.wrapping_add(1);
            obs.set(counter);
            registry.clear();
        });
    });

    group.finish();
}

/// `Observable::subscribe_changes` listener fanout cost.
///
/// Registers N callbacks via the public `Observable::subscribe_changes` API and
/// measures how long `.set` takes to walk them. Keeps the subscriptions
/// in a `Vec` so they stay alive for the whole bench.
fn bench_observable_listeners(c: &mut Criterion) {
    let mut group = c.benchmark_group("observable_listeners");

    for n in [10_usize, 50] {
        group.bench_with_input(BenchmarkId::new("count", n), &n, |b, &n| {
            let obs: Observable<i32> = Observable::new(0);
            // Keep the Subscription handles alive for the entire iter loop.
            let _subs: Vec<_> = (0..n)
                .map(|_| {
                    let sink = std::sync::atomic::AtomicI32::new(0);
                    let sink = std::sync::Arc::new(sink);
                    let sink_clone = sink.clone();
                    obs.subscribe_changes(move |&v| {
                        sink_clone.store(v, std::sync::atomic::Ordering::Relaxed);
                    })
                })
                .collect();

            let mut counter: i32 = 0;
            iter_custom_tracked(b, &format!("observable_listeners/count/{n}"), || {
                counter = counter.wrapping_add(1);
                obs.set(counter);
            });
        });
    }

    group.finish();
}

/// A10 — `InteractionBindings::builder` single-lock acquisition cost.
///
/// Each `.build()` takes `state_storage().write()` exactly once and
/// materialises the requested slot bindings. Previously, the per-
/// composite tuple helpers (`create_button_bindings`,
/// `create_checkbox_bindings`, …) called `use_state` once per slot —
/// 3–4 write-lock acquires per element, multiplied across every
/// interactive composite in the tree. A dashboard with 50 buttons
/// did ~200 lock acquires per rebuild; the builder collapses it to
/// 50 (one per element).
///
/// Bench shape: build the 4-slot canonical bundle 50 times per iter.
/// A regression that re-engages per-slot lock acquisition surfaces
/// here as a wall-time / alloc-budget bump.
fn bench_interaction_bindings_builder(c: &mut Criterion) {
    use kui::Environment;
    use kui::component::BuildContext;
    use kui::component::interactive::InteractionBindings;

    let mut group = c.benchmark_group("interaction_bindings");

    group.bench_function("builder_4_slots_50_elements", |b| {
        let (redraw_tx, _redraw_rx) = mpsc::channel(16);
        let clock = Arc::new(kui::animation::SystemAnimationClock)
            as Arc<dyn kui::animation::AnimationClock>;
        let scheduler = kui::scheduler::SchedulerBinding::new(clock, redraw_tx);
        let signal = scheduler.redraw_signal();
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(signal.clone()));
        let storage = Arc::new(RwLock::new(StateStorage::new(
            registry.clone(),
            signal.clone(),
        )));

        // Allocate 50 stable ElementIds up-front so per-iter cost is
        // dominated by the builder path, not id minting.
        let ids: Vec<ElementId> = (0..50).map(|_| ElementId::new()).collect();
        let env = Environment::new();

        iter_custom_tracked(
            b,
            "interaction_bindings/builder_4_slots_50_elements",
            || {
                let ctx = BuildContext::with_state_support(
                    &env,
                    registry.clone(),
                    storage.clone(),
                    signal.clone(),
                );
                let mut accum = 0_u8;
                for &id in &ids {
                    let bindings = InteractionBindings::builder(&ctx, id)
                        .hovered()
                        .pressed()
                        .focused()
                        .focus_visible()
                        .build();
                    // Touch the struct so the optimiser can't drop the call.
                    accum = accum.wrapping_add(u8::from(bindings.hovered.is_some()));
                }
                accum
            },
        );
    });

    group.finish();
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GraphWorkDelta {
    dependency_reads: u64,
    edge_additions: u64,
    detach_attempts: u64,
    capture_rollbacks: u64,
    scope_factory_runs: u64,
}

fn graph_delta(
    before: GraphDiagnosticsSnapshot,
    after: GraphDiagnosticsSnapshot,
) -> GraphWorkDelta {
    GraphWorkDelta {
        dependency_reads: after.dependency_reads - before.dependency_reads,
        edge_additions: after.edge_additions - before.edge_additions,
        detach_attempts: after.detach_attempts - before.detach_attempts,
        capture_rollbacks: after.capture_rollbacks - before.capture_rollbacks,
        scope_factory_runs: after.scope_factory_runs - before.scope_factory_runs,
    }
}

struct AlternationFixture {
    _runtime: tokio::runtime::Runtime,
    container: ViewContainer,
    selector: Observable<bool>,
    diagnostics: GraphDiagnosticsCapture,
    root_runs: Arc<AtomicUsize>,
    _unrelated: Vec<Observable<u64>>,
}

impl AlternationFixture {
    fn new(unrelated_count: usize) -> Self {
        let diagnostics = capture();
        let recorder = diagnostics.recorder();
        let selector = Observable::new(true);
        let source_a = Observable::new(1_u64);
        let source_b = Observable::new(2_u64);
        let root_selector = selector.clone();
        let root_a = source_a.clone();
        let root_b = source_b.clone();
        let root_runs = Arc::new(AtomicUsize::new(0));
        let root_runs_for_factory = Arc::clone(&root_runs);
        let factory: ViewFactory = Box::new(move || {
            root_runs_for_factory.fetch_add(1, Ordering::Relaxed);
            Box::new(
                Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    if ctx.read(&root_selector) {
                        let _ = ctx.read(&root_a);
                    } else {
                        let _ = ctx.read(&root_b);
                    }
                    Empty
                })
                .with_graph_diagnostics(recorder),
            )
        });
        let (runtime, container) = build_view_container(factory, Size::new(100.0, 40.0));
        let unrelated = (0..unrelated_count)
            .map(|value| Observable::new(value as u64))
            .collect();
        Self {
            _runtime: runtime,
            container,
            selector,
            diagnostics,
            root_runs,
            _unrelated: unrelated,
        }
    }

    fn step(&mut self) {
        self.selector.set(!self.selector.peek());
        let _ = self.container.rebuild();
    }

    fn assert_one_step(&mut self) -> GraphWorkDelta {
        let before = self.diagnostics.snapshot();
        self.step();
        let after = self.diagnostics.snapshot();
        assert_eq!(self.root_runs.load(Ordering::Relaxed), 1);
        assert_eq!(after.live_edges, 2);
        assert_eq!(after.source_census_passes, 0);
        let delta = graph_delta(before, after);
        assert_eq!(
            delta,
            GraphWorkDelta {
                dependency_reads: 2,
                edge_additions: 1,
                detach_attempts: 1,
                capture_rollbacks: 0,
                scope_factory_runs: 1,
            }
        );
        delta
    }
}

struct StableReadsFixture {
    _runtime: tokio::runtime::Runtime,
    container: ViewContainer,
    sources: Arc<Vec<Observable<u64>>>,
    diagnostics: GraphDiagnosticsCapture,
    root_runs: Arc<AtomicUsize>,
    next: u64,
    _unrelated: Vec<Observable<u64>>,
}

impl StableReadsFixture {
    fn new(unrelated_count: usize) -> Self {
        let diagnostics = capture();
        let recorder = diagnostics.recorder();
        let sources = Arc::new((0..8).map(Observable::new).collect::<Vec<_>>());
        let root_sources = Arc::clone(&sources);
        let root_runs = Arc::new(AtomicUsize::new(0));
        let root_runs_for_factory = Arc::clone(&root_runs);
        let factory: ViewFactory = Box::new(move || {
            root_runs_for_factory.fetch_add(1, Ordering::Relaxed);
            Box::new(
                Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    for source in root_sources.iter() {
                        let _ = ctx.read(source);
                    }
                    Empty
                })
                .with_graph_diagnostics(recorder),
            )
        });
        let (runtime, container) = build_view_container(factory, Size::new(100.0, 40.0));
        let unrelated = (0..unrelated_count)
            .map(|value| Observable::new(value as u64))
            .collect();
        Self {
            _runtime: runtime,
            container,
            sources,
            diagnostics,
            root_runs,
            next: 8,
            _unrelated: unrelated,
        }
    }

    fn step(&mut self) {
        self.next = self.next.wrapping_add(1);
        self.sources[0].set(self.next);
        let _ = self.container.rebuild();
    }

    fn assert_one_step(&mut self) -> GraphWorkDelta {
        let before = self.diagnostics.snapshot();
        self.step();
        let after = self.diagnostics.snapshot();
        assert_eq!(self.root_runs.load(Ordering::Relaxed), 1);
        assert_eq!(after.live_edges, 8);
        assert_eq!(after.source_census_passes, 0);
        let delta = graph_delta(before, after);
        assert_eq!(
            delta,
            GraphWorkDelta {
                dependency_reads: 8,
                edge_additions: 0,
                detach_attempts: 0,
                capture_rollbacks: 0,
                scope_factory_runs: 1,
            }
        );
        delta
    }
}

struct SiblingFixture {
    _runtime: tokio::runtime::Runtime,
    container: ViewContainer,
    source: Observable<u64>,
    observed: GraphDiagnosticsCapture,
    sibling: GraphDiagnosticsCapture,
    root_runs: Arc<AtomicUsize>,
    next: u64,
    _unrelated: Vec<Observable<u64>>,
}

impl SiblingFixture {
    fn new(unrelated_count: usize) -> Self {
        let observed = capture();
        let sibling = capture();
        let observed_recorder = observed.recorder();
        let sibling_recorder = sibling.recorder();
        let source = Observable::new(0_u64);
        let quiet = Observable::new(0_u64);
        let root_source = source.clone();
        let root_quiet = quiet.clone();
        let root_runs = Arc::new(AtomicUsize::new(0));
        let root_runs_for_factory = Arc::clone(&root_runs);
        let factory: ViewFactory = Box::new(move || {
            root_runs_for_factory.fetch_add(1, Ordering::Relaxed);
            let observed_scope = Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let _ = ctx.read(&root_source);
                Empty
            })
            .with_graph_diagnostics(observed_recorder);
            let sibling_scope = Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let _ = ctx.read(&root_quiet);
                Empty
            })
            .with_graph_diagnostics(sibling_recorder);
            Box::new(VStack::new((observed_scope, sibling_scope)))
        });
        let (runtime, container) = build_view_container(factory, Size::new(100.0, 40.0));
        let unrelated = (0..unrelated_count)
            .map(|value| Observable::new(value as u64))
            .collect();
        Self {
            _runtime: runtime,
            container,
            source,
            observed,
            sibling,
            root_runs,
            next: 0,
            _unrelated: unrelated,
        }
    }

    fn step(&mut self) {
        self.next = self.next.wrapping_add(1);
        self.source.set(self.next);
        let _ = self.container.rebuild();
    }

    fn assert_one_step(&mut self) -> (GraphWorkDelta, GraphWorkDelta) {
        let observed_before = self.observed.snapshot();
        let sibling_before = self.sibling.snapshot();
        self.step();
        let observed_after = self.observed.snapshot();
        let sibling_after = self.sibling.snapshot();
        assert_eq!(self.root_runs.load(Ordering::Relaxed), 1);
        assert_eq!(observed_after.live_edges, 1);
        assert_eq!(sibling_after.live_edges, 1);
        let observed_delta = graph_delta(observed_before, observed_after);
        let sibling_delta = graph_delta(sibling_before, sibling_after);
        assert_eq!(
            observed_delta,
            GraphWorkDelta {
                dependency_reads: 1,
                edge_additions: 0,
                detach_attempts: 0,
                capture_rollbacks: 0,
                scope_factory_runs: 1,
            }
        );
        assert_eq!(
            sibling_delta,
            GraphWorkDelta {
                dependency_reads: 0,
                edge_additions: 0,
                detach_attempts: 0,
                capture_rollbacks: 0,
                scope_factory_runs: 0,
            }
        );
        (observed_delta, sibling_delta)
    }
}

struct MountUnmountFixture {
    _runtime: tokio::runtime::Runtime,
    container: ViewContainer,
    visible: Observable<bool>,
    diagnostics: GraphDiagnosticsCapture,
    root_runs: Arc<AtomicUsize>,
    dependency_count: usize,
    _unrelated: Vec<Observable<u64>>,
}

impl MountUnmountFixture {
    fn new(dependency_count: usize, unrelated_count: usize) -> Self {
        let diagnostics = capture();
        let recorder = diagnostics.recorder();
        let visible = Observable::new(false);
        let sources = Arc::new(
            (0..dependency_count)
                .map(|value| Observable::new(value as u64))
                .collect::<Vec<_>>(),
        );
        let root_visible = visible.clone();
        let root_sources = Arc::clone(&sources);
        let root_runs = Arc::new(AtomicUsize::new(0));
        let root_runs_for_factory = Arc::clone(&root_runs);
        let factory: ViewFactory = Box::new(move || {
            root_runs_for_factory.fetch_add(1, Ordering::Relaxed);
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                if ctx.read(&root_visible) {
                    let sources = Arc::clone(&root_sources);
                    let child_recorder = recorder.clone();
                    DynView::new(Box::new(
                        Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                            for source in sources.iter() {
                                let _ = ctx.read(source);
                            }
                            Empty
                        })
                        .with_graph_diagnostics(child_recorder),
                    ))
                } else {
                    DynView::new(Box::new(Empty))
                }
            }))
        });
        let (runtime, container) = build_view_container(factory, Size::new(100.0, 40.0));
        let unrelated = (0..unrelated_count)
            .map(|value| Observable::new(value as u64))
            .collect();
        Self {
            _runtime: runtime,
            container,
            visible,
            diagnostics,
            root_runs,
            dependency_count,
            _unrelated: unrelated,
        }
    }

    fn step(&mut self) {
        self.visible.set(!self.visible.peek());
        let _ = self.container.rebuild();
    }

    fn assert_cycle(&mut self) -> GraphWorkDelta {
        assert!(!self.visible.peek());
        let before = self.diagnostics.snapshot();
        self.step();
        self.step();
        let after = self.diagnostics.snapshot();
        assert_eq!(self.root_runs.load(Ordering::Relaxed), 1);
        assert_eq!(after.live_edges, 0);
        assert_eq!(after.peak_live_edges, self.dependency_count as u64);
        assert_eq!(after.source_census_passes, 0);
        let delta = graph_delta(before, after);
        assert_eq!(
            delta,
            GraphWorkDelta {
                dependency_reads: self.dependency_count as u64,
                edge_additions: self.dependency_count as u64,
                detach_attempts: self.dependency_count as u64,
                capture_rollbacks: 0,
                scope_factory_runs: 1,
            }
        );
        delta
    }
}

fn bench_transactional_dependencies(c: &mut Criterion) {
    let mut dependency_group = c.benchmark_group("reactive_dependency");

    let mut isolated = AlternationFixture::new(0);
    let isolated_delta = isolated.assert_one_step();
    let mut alternation = AlternationFixture::new(100_000);
    assert_eq!(alternation.assert_one_step(), isolated_delta);
    dependency_group.bench_function("one_of_two_alternation", |b| {
        iter_custom_tracked(b, "reactive_dependency/one_of_two_alternation", || {
            alternation.step()
        });
    });

    let mut isolated = StableReadsFixture::new(0);
    let isolated_delta = isolated.assert_one_step();
    let mut stable_reads = StableReadsFixture::new(100_000);
    assert_eq!(stable_reads.assert_one_step(), isolated_delta);
    dependency_group.bench_function("eight_stable_reads", |b| {
        iter_custom_tracked(b, "reactive_dependency/eight_stable_reads", || {
            stable_reads.step()
        });
    });

    dependency_group.finish();

    let mut scope_group = c.benchmark_group("reactive_scope");

    let mut isolated = SiblingFixture::new(0);
    let isolated_delta = isolated.assert_one_step();
    let mut sibling = SiblingFixture::new(100_000);
    assert_eq!(sibling.assert_one_step(), isolated_delta);
    scope_group.bench_function("sibling_isolated_rebuild", |b| {
        iter_custom_tracked(b, "reactive_scope/sibling_isolated_rebuild", || {
            sibling.step()
        });
    });

    const DEPENDENCIES: usize = 8;
    let mut isolated = MountUnmountFixture::new(DEPENDENCIES, 0);
    let isolated_delta = isolated.assert_cycle();
    let mut mount_unmount = MountUnmountFixture::new(DEPENDENCIES, 100_000);
    assert_eq!(mount_unmount.assert_cycle(), isolated_delta);
    scope_group.bench_function("mount_unmount_k_dependencies", |b| {
        iter_custom_tracked(b, "reactive_scope/mount_unmount_k_dependencies", || {
            mount_unmount.step()
        });
    });

    scope_group.finish();
}

criterion_group!(
    benches,
    bench_arc_clone_churn,
    bench_binding_update,
    bench_observable_set,
    bench_observable_listeners,
    bench_interaction_bindings_builder,
    bench_transactional_dependencies,
);

criterion_main!(benches);
