//! type-mismatch and dirty-clean rebuild path tests.

use super::support::*;

#[test]
fn test_reconcile_any_rebuilds_element_without_dirty_tracking() {
    // Elements WITHOUT dirty tracking (dirty_flags_mut returns None) are always
    // rebuilt because we can't know if they're dirty or clean.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    // Build initial element
    let view = TrackedView::new(1, mount_count.clone(), unmount_count.clone());
    let mut element = ElementNode::new(view.build(&mut ctx));

    // Element is freshly built - dirty flags should be default (clean for leaf elements)
    // Since TrackedElement doesn't override dirty_flags_mut(), it returns None
    assert!(!element.any_dirty());

    // reconcile_any should REBUILD because element has no dirty tracking
    let view2 = TrackedView::new(2, mount_count, unmount_count);
    let (changed, type_matched) = Reconciler::reconcile_any(&view2, element.as_mut(), &mut ctx);

    // Was rebuilt and data changed
    assert!(changed);
    assert!(type_matched);
}

#[test]
fn test_reconcile_any_rebuilds_element_without_dirty_tracking_rect() {
    // RectElement doesn't have dirty flags, so it will always be rebuilt.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = RectView::new().size(10.0, 10.0);
    let mut element = ElementNode::new(view.build(&mut ctx));

    // RectElement doesn't have dirty flags (dirty_flags_mut returns None)
    // So it will always be rebuilt
    let view2 = RectView::new().size(20.0, 20.0);
    let (changed, type_matched) = Reconciler::reconcile_any(&view2, element.as_mut(), &mut ctx);

    // Element was rebuilt and data changed
    assert!(changed);
    assert!(type_matched);
}

#[test]
fn test_reconcile_any_type_mismatch() {
    use crate::component::VStack;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    // Build a VStack element (which has dirty flags)
    let view1 = VStack::new((RectView::new(),));
    let mut element = ElementNode::new(view1.build(&mut ctx));

    // VStack elements are created with needs_rebuild=true
    assert!(element.any_dirty());

    // Try to reconcile with Empty view (different type)
    let view2 = Empty;
    let (changed, type_matched) = Reconciler::reconcile_any(&view2, element.as_mut(), &mut ctx);

    // Should indicate type mismatch so caller can replace
    assert!(changed);
    assert!(!type_matched);
}

#[test]
fn test_reconcile_any_clean_element_type_mismatch_not_skipped() {
    // CRITICAL: A clean element with wrong type must NOT be skipped
    // This test verifies the type check happens BEFORE dirty check
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    // Build a clean element (TrackedElement has no dirty flags, so any_dirty() returns false)
    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));
    let view1 = TrackedView::new(1, mount_count.clone(), unmount_count.clone());
    let mut element = ElementNode::new(view1.build(&mut ctx));

    // Verify element is clean
    assert!(!element.any_dirty());

    // Try to reconcile with a different type (Empty)
    // Even though the element is clean, type mismatch should return (true, false)
    let view2 = Empty;
    let (changed, type_matched) = Reconciler::reconcile_any(&view2, element.as_mut(), &mut ctx);

    // Should indicate type mismatch (not skip due to clean)
    assert!(changed);
    assert!(!type_matched);
}

#[test]
fn test_root_reconcile_always_rebuilds_without_dirty_tracking() {
    // Elements WITHOUT dirty tracking are always rebuilt.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    // Build initial element (TrackedElement has no dirty flags)
    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));
    let view = TrackedView::new(1, mount_count.clone(), unmount_count.clone());
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);

    // First reconcile sets needs_layout to true
    assert!(reconciler.needs_layout());
    reconciler.clear_needs_layout();

    // Second reconcile with same type, different data
    // TrackedElement has no dirty tracking, so it will always be rebuilt
    let view2 = TrackedView::new(2, mount_count.clone(), unmount_count.clone());
    let needs_layout = reconciler.reconcile(&view2, &mut build_ctx, &mut mount_ctx);

    // Was rebuilt because no dirty tracking, and data changed
    assert!(needs_layout);
    assert!(reconciler.needs_layout());
}

#[test]
fn test_root_reconcile_type_mismatch_not_skipped_even_if_clean() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    // Build initial element (TrackedElement is clean - no dirty flags)
    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));
    let view = TrackedView::new(1, mount_count.clone(), unmount_count.clone());
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
    reconciler.clear_needs_layout();

    assert_eq!(mount_count.load(Ordering::SeqCst), 1);
    assert_eq!(unmount_count.load(Ordering::SeqCst), 0);

    // Reconcile with different type - must replace even though old element is clean
    let view2 = Empty;
    let needs_layout = reconciler.reconcile(&view2, &mut build_ctx, &mut mount_ctx);

    // Should NOT skip - type mismatch requires replacement
    assert!(needs_layout);
    assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
}

// ========================================================================
// Dirty-skip and state change flow tests
// ========================================================================
