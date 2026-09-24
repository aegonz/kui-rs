//! Lifecycle ownership for ScrollView children.

use super::support::*;

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::component::data::LifecycleScope;
use crate::component::{Lifecycle, View};
use crate::lifecycle::{LifecycleContext, MountContext, RuntimeContext};
use crate::reconciler::Reconciler;

fn probed_scroll_view(
    mounts: &Arc<AtomicUsize>,
    unmounts: &Arc<AtomicUsize>,
    env: &Environment,
    harness: &crate::test_redraw::TestRedrawHarness,
    runtime: &tokio::runtime::Runtime,
) -> ScrollViewElement {
    let mount_counter = Arc::clone(mounts);
    let unmount_counter = Arc::clone(unmounts);
    let content = LifecycleScope::new(Empty)
        .on_mount(move |_| {
            mount_counter.fetch_add(1, Ordering::SeqCst);
        })
        .on_unmount(move |_| {
            unmount_counter.fetch_add(1, Ordering::SeqCst);
        });
    let mut build_ctx = harness.build_context(env);
    build_ctx.set_runtime_context(Some(RuntimeContext::new(runtime.handle().clone())));
    ScrollView::vertical(content).build(&mut build_ctx)
}

fn mount_context(
    harness: &crate::test_redraw::TestRedrawHarness,
    runtime: &tokio::runtime::Runtime,
) -> MountContext {
    MountContext::new(runtime.handle().clone(), Arc::clone(&harness.scheduler))
        .with_dirty_registry(Arc::clone(&harness.registry))
}

#[test]
fn reconciler_is_sole_recursive_owner_for_scroll_view_children() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let mounts = Arc::new(AtomicUsize::new(0));
    let unmounts = Arc::new(AtomicUsize::new(0));
    let mut element = probed_scroll_view(&mounts, &unmounts, &env, &harness, &runtime);

    // A composite hook owns only the composite's resources. Recursing into
    // child lifecycle is exclusively the reconciler's responsibility.
    let mut mount_ctx = mount_context(&harness, &runtime);
    Lifecycle::on_mount(&mut element, &mut mount_ctx);
    let lifecycle_ctx = LifecycleContext::new(
        Instant::now(),
        RuntimeContext::new(runtime.handle().clone()),
    )
    .with_state_storage(Some(Arc::clone(&harness.storage)));
    Lifecycle::on_unmount(&mut element, &lifecycle_ctx);

    assert_eq!(mounts.load(Ordering::SeqCst), 0);
    assert_eq!(unmounts.load(Ordering::SeqCst), 0);
}

#[test]
fn reconciler_mounts_and_unmounts_scroll_view_content_exactly_once() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let runtime_ctx = RuntimeContext::new(runtime.handle().clone());
    let mounts = Arc::new(AtomicUsize::new(0));
    let unmounts = Arc::new(AtomicUsize::new(0));
    let mut element = probed_scroll_view(&mounts, &unmounts, &env, &harness, &runtime);

    let mut mount_ctx = mount_context(&harness, &runtime);
    Reconciler::mount_tree(&mut element, &mut mount_ctx);
    Reconciler::unmount_tree_with_cleanup(&mut element, Some(&harness.storage), &runtime_ctx);

    assert_eq!(mounts.load(Ordering::SeqCst), 1);
    assert_eq!(unmounts.load(Ordering::SeqCst), 1);
}
