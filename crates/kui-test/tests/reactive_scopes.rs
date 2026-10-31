//! End-to-end contracts for transactional reactive scopes.
//!
//! These tests began as the hard cut's RED contracts and remain the executable
//! proof for `Reactive`, `ReactiveContext`, and once-only root blueprints.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kui::component::layout::VStack;
use kui::component::primitives::{Empty, TextView};
use kui::reactive::diagnostics;
use kui::state::{Binding, Observable};
use kui::{AnyView, Reactive, ReactiveContext};
use kui_test::Harness;

fn runs(counter: &AtomicUsize) -> usize {
    counter.load(Ordering::SeqCst)
}

fn alternation_work_with_unrelated_sources(unrelated_count: usize) -> (u64, u64, u64, u64) {
    let diagnostics = diagnostics::capture();
    let recorder = diagnostics.recorder();
    let selector = Observable::new(true);
    let source_a = Observable::new(1_u32);
    let source_b = Observable::new(2_u32);
    let root_selector = selector.clone();
    let root_a = source_a.clone();
    let root_b = source_b.clone();
    let root_runs = Arc::new(AtomicUsize::new(0));
    let root_runs_for_factory = Arc::clone(&root_runs);
    let _unrelated = (0..unrelated_count)
        .map(|value| Observable::new(value as u32))
        .collect::<Vec<_>>();

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        root_runs_for_factory.fetch_add(1, Ordering::SeqCst);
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
    harness.pump_until_idle();
    let before = diagnostics.snapshot();

    selector.set(false);
    harness.pump_until_idle();
    let after = diagnostics.snapshot();

    assert_eq!(runs(&root_runs), 1);
    assert_eq!(after.live_edges, 2);
    assert_eq!(after.peak_live_edges, 3);
    assert_eq!(after.source_census_passes, 0);
    (
        after.dependency_reads - before.dependency_reads,
        after.edge_additions - before.edge_additions,
        after.detach_attempts - before.detach_attempts,
        after.scope_factory_runs - before.scope_factory_runs,
    )
}

#[test]
fn root_blueprint_factory_runs_once_across_reactive_writes() {
    let value = Observable::new(0_u32);
    let value_for_root = value.clone();
    let scope_runs = Arc::new(AtomicUsize::new(0));
    let scope_runs_for_root = Arc::clone(&scope_runs);
    let root_runs = Arc::new(AtomicUsize::new(0));
    let root_runs_for_factory = Arc::clone(&root_runs);

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        root_runs_for_factory.fetch_add(1, Ordering::SeqCst);
        Box::new(Reactive::scope({
            let value = value_for_root.clone();
            let scope_runs = Arc::clone(&scope_runs_for_root);
            move |ctx: &mut ReactiveContext<'_>| {
                scope_runs.fetch_add(1, Ordering::SeqCst);
                TextView::new(format!("value {}", ctx.read(&value)))
            }
        }))
    });
    harness.pump_until_idle();

    for next in 1..=64 {
        value.set(next);
        harness.pump_until_idle();
    }

    assert_eq!(runs(&root_runs), 1);
    assert_eq!(runs(&scope_runs), 65);
    harness.snapshot().assert_contains_text("value 64");
}

#[test]
fn alternation_graph_work_is_invariant_to_one_hundred_thousand_unrelated_sources() {
    let isolated = alternation_work_with_unrelated_sources(0);
    let crowded = alternation_work_with_unrelated_sources(100_000);

    assert_eq!(isolated, (2, 1, 1, 1));
    assert_eq!(crowded, isolated);
}

#[test]
fn writing_one_scope_never_rebuilds_its_sibling() {
    let source_a = Observable::new(0_u32);
    let source_b = Observable::new(0_u32);
    let root_a = source_a.clone();
    let root_b = source_b.clone();
    let runs_a = Arc::new(AtomicUsize::new(0));
    let runs_b = Arc::new(AtomicUsize::new(0));
    let root_runs_a = Arc::clone(&runs_a);
    let root_runs_b = Arc::clone(&runs_b);

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        let scope_a = Reactive::scope({
            let source = root_a.clone();
            let counter = Arc::clone(&root_runs_a);
            move |ctx: &mut ReactiveContext<'_>| {
                counter.fetch_add(1, Ordering::SeqCst);
                TextView::new(format!("A {}", ctx.read(&source)))
            }
        });
        let scope_b = Reactive::scope({
            let source = root_b.clone();
            let counter = Arc::clone(&root_runs_b);
            move |ctx: &mut ReactiveContext<'_>| {
                counter.fetch_add(1, Ordering::SeqCst);
                TextView::new(format!("B {}", ctx.read(&source)))
            }
        });
        Box::new(VStack::new((scope_a, scope_b)))
    });
    harness.pump_until_idle();
    assert_eq!((runs(&runs_a), runs(&runs_b)), (1, 1));

    source_a.set(1);
    harness.pump_until_idle();

    assert_eq!(runs(&runs_a), 2);
    assert_eq!(runs(&runs_b), 1, "the quiet sibling factory must not run");
    let snapshot = harness.snapshot();
    snapshot.assert_contains_text("A 1");
    snapshot.assert_contains_text("B 0");
}

#[test]
fn dirty_descendant_reuses_outer_scope_description() {
    let outer_source = Observable::new(0_u32);
    let inner_source = Observable::new(0_u32);
    let root_outer = outer_source.clone();
    let root_inner = inner_source.clone();
    let outer_runs = Arc::new(AtomicUsize::new(0));
    let inner_runs = Arc::new(AtomicUsize::new(0));
    let root_outer_runs = Arc::clone(&outer_runs);
    let root_inner_runs = Arc::clone(&inner_runs);

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope({
            let outer_source = root_outer.clone();
            let inner_source = root_inner.clone();
            let outer_runs = Arc::clone(&root_outer_runs);
            let inner_runs = Arc::clone(&root_inner_runs);
            move |ctx: &mut ReactiveContext<'_>| {
                outer_runs.fetch_add(1, Ordering::SeqCst);
                let outer = ctx.read(&outer_source);
                VStack::new((
                    TextView::new(format!("outer {outer}")),
                    Reactive::scope({
                        let inner_source = inner_source.clone();
                        let inner_runs = Arc::clone(&inner_runs);
                        move |ctx: &mut ReactiveContext<'_>| {
                            inner_runs.fetch_add(1, Ordering::SeqCst);
                            TextView::new(format!("inner {}", ctx.read(&inner_source)))
                        }
                    }),
                ))
            }
        }))
    });
    harness.pump_until_idle();
    assert_eq!((runs(&outer_runs), runs(&inner_runs)), (1, 1));

    inner_source.set(7);
    harness.pump_until_idle();

    assert_eq!(
        runs(&outer_runs),
        1,
        "a clean scope walked only for a dirty descendant must skip its factory"
    );
    assert_eq!(runs(&inner_runs), 2);
    harness.snapshot().assert_contains_text("inner 7");

    outer_source.set(9);
    harness.pump_until_idle();
    assert_eq!(runs(&outer_runs), 2);
    harness.snapshot().assert_contains_text("outer 9");
}

#[test]
fn conditional_read_unsubscribes_old_source_after_successful_pass() {
    let selector = Observable::new(true);
    let source_a = Observable::new(0_u32);
    let source_b = Observable::new(0_u32);
    let root_selector = selector.clone();
    let root_a = source_a.clone();
    let root_b = source_b.clone();
    let scope_runs = Arc::new(AtomicUsize::new(0));
    let root_runs = Arc::clone(&scope_runs);

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            root_runs.fetch_add(1, Ordering::SeqCst);
            if ctx.read(&root_selector) {
                TextView::new(format!("A {}", ctx.read(&root_a)))
            } else {
                TextView::new(format!("B {}", ctx.read(&root_b)))
            }
        }))
    });
    harness.pump_until_idle();
    assert_eq!(selector.subscriber_count(), 1);
    assert_eq!(source_a.subscriber_count(), 1);
    assert_eq!(source_b.subscriber_count(), 0);

    selector.set(false);
    harness.pump_until_idle();
    assert_eq!(selector.subscriber_count(), 1);
    assert_eq!(source_a.subscriber_count(), 0);
    assert_eq!(source_b.subscriber_count(), 1);

    let after_switch = runs(&scope_runs);
    source_a.set(1);
    assert!(
        !harness.has_any_pending_dirty_work(),
        "the removed A edge must not schedule work"
    );
    harness.pump_until_idle();
    assert_eq!(runs(&scope_runs), after_switch);

    source_b.set(1);
    assert!(harness.has_any_pending_dirty_work());
    harness.pump_until_idle();
    assert_eq!(runs(&scope_runs), after_switch + 1);
}

#[test]
fn panic_during_scope_pass_rolls_back_dependency_graph() {
    let selector = Observable::new(0_u8);
    let source_a = Observable::new(10_u32);
    let source_b = Observable::new(20_u32);
    let root_selector = selector.clone();
    let root_a = source_a.clone();
    let root_b = source_b.clone();

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(
            move |ctx: &mut ReactiveContext<'_>| match ctx.read(&root_selector) {
                0 => TextView::new(format!("A {}", ctx.read(&root_a))),
                _ => {
                    let _ = ctx.read(&root_b);
                    panic!("intentional scope-pass panic after reading B");
                }
            },
        ))
    });
    harness.pump_until_idle();
    assert_eq!(selector.subscriber_count(), 1);
    assert_eq!(source_a.subscriber_count(), 1);
    assert_eq!(source_b.subscriber_count(), 0);

    selector.set(1);
    let unwind = catch_unwind(AssertUnwindSafe(|| harness.pump()));
    assert!(unwind.is_err(), "the scope panic must resume outside pump");

    assert_eq!(selector.subscriber_count(), 1);
    assert_eq!(source_a.subscriber_count(), 1);
    assert_eq!(source_b.subscriber_count(), 0);
}

#[test]
fn unread_binding_does_not_rebuild_scope() {
    let published_binding = Arc::new(Mutex::new(None::<Binding<u32>>));
    let root_binding = Arc::clone(&published_binding);
    let scope_runs = Arc::new(AtomicUsize::new(0));
    let root_runs = Arc::clone(&scope_runs);

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            root_runs.fetch_add(1, Ordering::SeqCst);
            let binding = ctx.state(0, || 0_u32);
            *root_binding.lock().expect("binding handoff mutex poisoned") = Some(binding);
            Empty
        }))
    });
    harness.pump_until_idle();
    assert_eq!(runs(&scope_runs), 1);

    let binding = published_binding
        .lock()
        .expect("binding handoff mutex poisoned")
        .clone()
        .expect("scope must publish its binding on mount");
    binding.set(1);

    assert!(
        !harness.has_any_pending_dirty_work(),
        "creating or handing off state is not a reactive read"
    );
    harness.pump_until_idle();
    assert_eq!(runs(&scope_runs), 1);
}

#[test]
fn unmount_cost_tracks_scope_dependencies_not_live_sources() {
    let graph_diagnostics = diagnostics::capture();
    let graph_recorder = graph_diagnostics.recorder();
    let _unrelated = (0..100_000)
        .map(|index| Observable::new(index as u32))
        .collect::<Vec<_>>();
    let source_a = Observable::new(1_u32);
    let source_b = Observable::new(2_u32);
    let source_c = Observable::new(3_u32);
    let root_a = source_a.clone();
    let root_b = source_b.clone();
    let root_c = source_c.clone();

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(
            Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let _ = ctx.read(&root_a);
                let _ = ctx.read(&root_b);
                let _ = ctx.read(&root_c);
                Empty
            })
            .with_graph_diagnostics(graph_recorder),
        )
    });
    harness.pump_until_idle();
    assert_eq!(source_a.subscriber_count(), 1);
    assert_eq!(source_b.subscriber_count(), 1);
    assert_eq!(source_c.subscriber_count(), 1);

    drop(harness);
    let observed = graph_diagnostics.snapshot();

    assert_eq!(observed.edge_additions, 3);
    assert_eq!(observed.detach_attempts, 3);
    assert_eq!(observed.scope_factory_runs, 1);
    assert_eq!(observed.live_edges, 0);
    assert_eq!(observed.peak_live_edges, 3);
    assert_eq!(observed.source_census_passes, 0);
    assert_eq!(source_a.subscriber_count(), 0);
    assert_eq!(source_b.subscriber_count(), 0);
    assert_eq!(source_c.subscriber_count(), 0);
}

#[test]
fn shared_observable_invalidates_each_window_registry() {
    let shared = Observable::new(0_u32);
    let root_a = shared.clone();
    let root_b = shared.clone();
    let runs_a = Arc::new(AtomicUsize::new(0));
    let runs_b = Arc::new(AtomicUsize::new(0));
    let root_runs_a = Arc::clone(&runs_a);
    let root_runs_b = Arc::clone(&runs_b);

    let mut window_a = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            root_runs_a.fetch_add(1, Ordering::SeqCst);
            TextView::new(format!("A {}", ctx.read(&root_a)))
        }))
    });
    let mut window_b = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            root_runs_b.fetch_add(1, Ordering::SeqCst);
            TextView::new(format!("B {}", ctx.read(&root_b)))
        }))
    });
    window_a.pump_until_idle();
    window_b.pump_until_idle();
    assert_eq!(shared.subscriber_count(), 2);

    shared.set(1);
    assert!(window_a.has_any_pending_dirty_work());
    assert!(window_b.has_any_pending_dirty_work());
    window_a.pump_until_idle();
    window_b.pump_until_idle();
    assert_eq!((runs(&runs_a), runs(&runs_b)), (2, 2));

    drop(window_a);
    assert_eq!(shared.subscriber_count(), 1);
    let b_before = runs(&runs_b);
    shared.set(2);
    assert!(window_b.has_any_pending_dirty_work());
    window_b.pump_until_idle();
    assert_eq!(runs(&runs_b), b_before + 1);
    assert_eq!(shared.subscriber_count(), 1);
}
