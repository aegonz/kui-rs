//! Reconciler::new/default + build / rebuild / clear / drop tests.

use super::support::*;

#[test]
fn test_reconciler_new() {
    let reconciler = Reconciler::for_test_only();
    assert!(!reconciler.has_root());
    assert!(reconciler.root().is_none());
}

#[test]
fn test_reconciler_default() {
    // Reconciler no longer implements Default; use the test-only
    // constructor that wraps `RuntimeContext::new(Handle::current())`.
    let reconciler = Reconciler::for_test_only();
    assert!(!reconciler.has_root());
}

#[test]
fn reconciler_layout_drains_reuse_dirty_storage_without_allocating() {
    use crate::alloc_counter::AllocSnapshot;

    let mut reconciler = Reconciler::for_test_only();
    let id = ElementId::new();
    let mut drained = FxHashSet::default();
    for _ in 0..4 {
        reconciler.layout_dirty_ids.insert(id);
        reconciler.drain_layout_dirty_ids_into(&mut drained);
        assert!(drained.contains(&id));
    }

    let before = AllocSnapshot::current_thread();
    for _ in 0..64 {
        reconciler.layout_dirty_ids.insert(id);
        reconciler.drain_layout_dirty_ids_into(&mut drained);
        assert_eq!(drained.len(), 1);
        assert!(drained.contains(&id));
        assert!(reconciler.layout_dirty_ids.is_empty());
    }
    let delta = AllocSnapshot::current_thread().delta_since(before);

    assert_eq!(
        delta.allocs, 0,
        "64 warm reconciler layout drains: {delta:?}"
    );
}

#[test]
fn idle_shrink_releases_reconciler_spike_buffers() {
    let mut reconciler = Reconciler::for_test_only();
    let start = std::time::Instant::now();
    for peak in [
        &mut reconciler.layout_dirty_ids_peak,
        &mut reconciler.rebuild_dirty_scratch_peak,
        &mut reconciler.paint_dirty_scratch_peak,
    ] {
        *peak = crate::reactive::RetainedSetPeak::new(start);
        peak.record(100_000);
    }
    for set in [
        &mut reconciler.layout_dirty_ids,
        &mut reconciler.rebuild_dirty_scratch,
        &mut reconciler.paint_dirty_scratch,
    ] {
        set.extend((0..100_000).map(|_| ElementId::new()));
        set.clear();
        assert!(set.capacity() >= 100_000);
    }
    let pending = ElementId::new();
    reconciler.layout_dirty_ids.insert(pending);

    for elapsed in [1, 2, 3] {
        reconciler.shrink_idle_capacity(start + std::time::Duration::from_secs(elapsed));
        assert!(reconciler.rebuild_dirty_scratch.capacity() >= 100_000);
        assert!(reconciler.paint_dirty_scratch.capacity() >= 100_000);
        assert!(reconciler.layout_dirty_ids.capacity() >= 100_000);
    }
    reconciler.shrink_idle_capacity(start + std::time::Duration::from_secs(4));

    assert!(reconciler.rebuild_dirty_scratch.capacity() <= 128);
    assert!(reconciler.paint_dirty_scratch.capacity() <= 128);
    assert!(reconciler.layout_dirty_ids.contains(&pending));
    assert!(reconciler.layout_dirty_ids.capacity() <= 128);
}

#[test]
fn test_initial_build() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));
    let view = TrackedView::new(1, mount_count.clone(), unmount_count.clone());

    let changed = reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);

    assert!(changed);
    assert!(reconciler.has_root());
    assert!(reconciler.needs_layout());
    assert_eq!(mount_count.load(Ordering::SeqCst), 1);
    assert_eq!(unmount_count.load(Ordering::SeqCst), 0);
}

#[test]
fn test_rebuild_same_type() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    // Initial build
    let view1 = TrackedView::new(1, mount_count.clone(), unmount_count.clone());
    reconciler.reconcile(&view1, &mut build_ctx, &mut mount_ctx);
    assert_eq!(mount_count.load(Ordering::SeqCst), 1);

    reconciler.clear_needs_layout();

    // Rebuild with same type, same data
    let view2 = TrackedView::new(1, mount_count.clone(), unmount_count.clone());
    let changed = reconciler.reconcile(&view2, &mut build_ctx, &mut mount_ctx);

    assert!(!changed); // Same data, no change
    assert_eq!(mount_count.load(Ordering::SeqCst), 1); // No re-mount
    assert_eq!(unmount_count.load(Ordering::SeqCst), 0);
}

#[test]
fn test_rebuild_same_type_element_without_dirty_tracking_always_rebuilds() {
    // Elements WITHOUT dirty tracking (dirty_flags_mut returns None) are always
    // rebuilt because we can't know if they're dirty or clean.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    // Initial build
    let view1 = TrackedView::new(1, mount_count.clone(), unmount_count.clone());
    reconciler.reconcile(&view1, &mut build_ctx, &mut mount_ctx);

    reconciler.clear_needs_layout();

    // Rebuild with same type, different data
    // TrackedElement has no dirty flags, so it will always be rebuilt
    let view2 = TrackedView::new(2, mount_count.clone(), unmount_count.clone());
    let changed = reconciler.reconcile(&view2, &mut build_ctx, &mut mount_ctx);

    // Element was rebuilt because it has no dirty tracking
    assert!(changed); // Data changed (1 -> 2)
    assert!(reconciler.needs_layout());
    assert_eq!(mount_count.load(Ordering::SeqCst), 1); // No re-mount
    assert_eq!(unmount_count.load(Ordering::SeqCst), 0);
}

#[test]
fn test_replace_different_type() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    // Initial build with TrackedView
    let view1 = TrackedView::new(1, mount_count.clone(), unmount_count.clone());
    reconciler.reconcile(&view1, &mut build_ctx, &mut mount_ctx);

    assert_eq!(mount_count.load(Ordering::SeqCst), 1);

    // Replace with different type (Empty)
    let view2 = Empty;
    reconciler.reconcile(&view2, &mut build_ctx, &mut mount_ctx);

    // Old element should be unmounted, new element mounted
    assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
    assert!(reconciler.has_root());
}

#[test]
fn test_clear() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    let view = TrackedView::new(1, mount_count.clone(), unmount_count.clone());
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);

    reconciler.clear();

    assert!(!reconciler.has_root());
    assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
}

#[test]
fn test_take_root() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    reconciler.reconcile(&Empty, &mut build_ctx, &mut mount_ctx);
    assert!(reconciler.has_root());

    let root = reconciler.take_root();
    assert!(root.is_some());
    assert!(!reconciler.has_root());
}

#[test]
fn test_root_mut() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    reconciler.reconcile(&RectView::new(), &mut build_ctx, &mut mount_ctx);

    let root = reconciler.root_mut();
    assert!(root.is_some());
}

#[test]
fn test_drop_unmounts() {
    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();
        let mut reconciler = Reconciler::for_test_only();

        let view = TrackedView::new(1, mount_count.clone(), unmount_count.clone());
        reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);

        assert_eq!(unmount_count.load(Ordering::SeqCst), 0);
        // reconciler dropped here
    }

    assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
}

#[test]
fn test_multiple_reconciliations() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    // Build -> Rebuild -> Rebuild
    for i in 1..=3 {
        let view = TrackedView::new(i, mount_count.clone(), unmount_count.clone());
        reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
    }

    // Should mount once, never unmount (same type throughout)
    assert_eq!(mount_count.load(Ordering::SeqCst), 1);
    assert_eq!(unmount_count.load(Ordering::SeqCst), 0);
}
