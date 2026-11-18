//! Dirty-flag propagation, registry drain, mark/clear tests.

use super::support::*;
use crate::component::DirtyKind;

#[test]
fn test_dirty_element_gets_rebuilt_and_cleared() {
    // This test demonstrates the ROOT RECONCILE flow specifically.
    // Initial root build now performs one rebuild pass to establish
    // subscriptions and clear dirty flags before the first frame.

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let view = DirtyTrackingView { value: 1 };
    let changed = reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
    assert!(changed); // First build always changes tree

    // The subscription-establishing rebuild cleared the initial dirty flag.
    let root = reconciler.root().unwrap();
    assert!(!root.any_dirty());

    reconciler.clear_needs_layout();

    // Second reconcile sees a clean matching root and skips.
    let view2 = DirtyTrackingView { value: 1 };
    let changed = reconciler.reconcile(&view2, &mut build_ctx, &mut mount_ctx);
    assert!(!changed); // Same value, no change

    let root = reconciler.root().unwrap();
    assert!(!root.any_dirty());

    reconciler.clear_needs_layout();

    // Third reconcile with different data - element is clean, SKIPPED!
    let view3 = DirtyTrackingView { value: 2 };
    let changed = reconciler.reconcile(&view3, &mut build_ctx, &mut mount_ctx);
    assert!(!changed); // Skipped due to dirty-skip

    // The element still has old value because rebuild was skipped
    let root = reconciler.root().unwrap();
    let elem = root
        .as_any()
        .downcast_ref::<DirtyTrackingElement>()
        .unwrap();
    assert_eq!(elem.value, 1); // Still old value!
}

#[test]
fn test_reconcile_any_clears_dirty_immediately() {
    // This test demonstrates that reconcile_any() clears dirty flags
    // immediately after rebuilding a matched element.

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    // Build a dirty element directly (simulating what build_root does)
    let view = DirtyTrackingView { value: 1 };
    let mut element = ElementNode::new(view.build(&mut ctx));

    // Element starts dirty (from build())
    assert!(element.any_dirty());

    // Call reconcile_any - this clears the flag IMMEDIATELY
    let view2 = DirtyTrackingView { value: 1 };
    let (changed, type_matched) = Reconciler::reconcile_any(&view2, element.as_mut(), &mut ctx);
    assert!(type_matched);
    assert!(!changed); // Same value

    // Flag is cleared immediately - no need for second reconcile
    assert!(!element.any_dirty());

    // Now if we try with different data, it's skipped
    let view3 = DirtyTrackingView { value: 999 };
    let (changed, _) = Reconciler::reconcile_any(&view3, element.as_mut(), &mut ctx);
    assert!(!changed); // Skipped - element was clean

    // Value unchanged
    let elem = element
        .as_any()
        .downcast_ref::<DirtyTrackingElement>()
        .unwrap();
    assert_eq!(elem.value, 1);
}

#[test]
fn test_marking_element_dirty_allows_rebuild() {
    // This test demonstrates the correct way to handle external state changes:
    // Mark the element dirty BEFORE calling reconcile.

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    // Initial build + one reconcile to clear dirty flag
    let view = DirtyTrackingView { value: 1 };
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
    reconciler.clear_needs_layout();
    // Second reconcile to clear the dirty flag from initial build
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
    reconciler.clear_needs_layout();

    // Element is now clean
    assert!(!reconciler.root().unwrap().any_dirty());

    // Simulate external state change: mark element dirty
    if let Some(root) = reconciler.root_mut()
        && let Some(flags) = root.dirty_flags_mut()
    {
        flags.mark_rebuild();
    }

    // Now element is dirty
    assert!(reconciler.root().unwrap().any_dirty());

    // Reconcile with new data - now it will rebuild
    let view2 = DirtyTrackingView { value: 2 };
    let changed = reconciler.reconcile(&view2, &mut build_ctx, &mut mount_ctx);
    assert!(changed); // Rebuilt because element was dirty

    // Element now has new value
    let root = reconciler.root().unwrap();
    let elem = root
        .as_any()
        .downcast_ref::<DirtyTrackingElement>()
        .unwrap();
    assert_eq!(elem.value, 2); // New value!

    // And dirty flag is cleared
    assert!(!root.any_dirty());
}

#[test]
fn test_dirty_skip_documentation() {
    // This test documents the dirty-skip behavior for future reference.
    //
    // IMPORTANT: The dirty-skip optimization means that clean elements are
    // NOT rebuilt, even if the view data has changed. This is by design for
    // performance reasons.
    //
    // For external data updates (like WebSocket streams) to work correctly,
    // one of these must happen:
    //
    // 1. The element must be marked dirty before reconcile is called, OR
    // 2. A wrapper element (like ForEach) must handle the change detection
    //
    // In practice, the current WidgetContainer architecture works because:
    // - Container.update() sets needs_rebuild = true
    // - Widget.view() creates NEW views with current state data
    // - These new views are compared against existing elements
    // - The comparison happens via rebuild_any(), which IS called when dirty
    //
    // The issue arises when:
    // - Element is built (dirty)
    // - First reconcile clears dirty flag
    // - External data changes
    // - Reconcile is called again
    // - Element is clean, so rebuild is SKIPPED
    //
    // This is a known limitation. The solution is to ensure elements that
    // depend on external state are marked dirty when that state changes.
    // This typically happens through:
    // - State<T>/AtomicState<T> tracking dirty status
    // - Widgets checking state.is_dirty() and marking elements dirty
    // - Or using a reactive system that automatically propagates changes

    // This test simply verifies the behavior is as documented
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = DirtyTrackingView { value: 1 };
    let mut element = ElementNode::new(view.build(&mut ctx));

    // Initially dirty
    assert!(element.any_dirty());

    // After reconcile_any, dirty flag is cleared
    let view2 = DirtyTrackingView { value: 1 };
    let (_, _) = Reconciler::reconcile_any(&view2, element.as_mut(), &mut ctx);
    assert!(!element.any_dirty());

    // Clean element with different data - skipped
    let view3 = DirtyTrackingView { value: 999 };
    let (changed, type_matched) = Reconciler::reconcile_any(&view3, element.as_mut(), &mut ctx);
    assert!(type_matched);
    assert!(!changed); // Skipped!

    // Element still has old value
    let elem = element
        .as_any()
        .downcast_ref::<DirtyTrackingElement>()
        .unwrap();
    assert_eq!(elem.value, 1); // Not 999!
}

// ========================================================================
// Reactive system integration tests
// ========================================================================

#[test]
/// Element with ElementId for reactive tracking.
fn test_reconciler_marks_dirty_from_registry() {
    // Test that reconcile() drains the dirty registry and marks elements dirty.
    let env = Environment::new();
    let dirty_registry = Arc::new(crate::reactive::DirtyRegistry::new());
    let mut build_ctx = BuildContext::with_dirty_registry(&env, dirty_registry.clone());
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    // Build initial tree
    let id = ElementId::new();
    let view = ReactiveView {
        value: 1,
        id: Some(id),
    };
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);

    // Clear dirty flag (simulate clean state after first reconcile)
    // Need a second reconcile to clear the initial dirty flag
    let view2 = ReactiveView {
        value: 1,
        id: Some(id),
    };
    reconciler.reconcile(&view2, &mut build_ctx, &mut mount_ctx);

    // Verify element is now clean
    assert!(!reconciler.root().unwrap().any_dirty());

    // Mark element dirty via registry (simulates a reactive state write)
    dirty_registry.mark_dirty(id);

    // Next reconcile should mark the element dirty before dirty-skip check
    let view3 = ReactiveView {
        value: 2,
        id: Some(id),
    };
    let changed = reconciler.reconcile(&view3, &mut build_ctx, &mut mount_ctx);

    // Element should have been rebuilt with new value
    assert!(changed);
    let root = reconciler.root().unwrap();
    let elem = root.as_any().downcast_ref::<ReactiveElement>().unwrap();
    assert_eq!(elem.value, 2);
}

#[test]
fn test_reconciler_drains_registry() {
    // Test that reconcile() drains the registry so IDs don't persist.
    let env = Environment::new();
    let dirty_registry = Arc::new(crate::reactive::DirtyRegistry::new());
    let mut build_ctx = BuildContext::with_dirty_registry(&env, dirty_registry.clone());
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    // Build initial tree
    let id = ElementId::new();
    let view = ReactiveView {
        value: 1,
        id: Some(id),
    };
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);

    // Mark dirty
    dirty_registry.mark_dirty(id);
    assert!(dirty_registry.has_dirty());

    // Reconcile - should drain registry
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);

    // Registry should be empty after reconcile
    assert!(!dirty_registry.has_dirty());
}

#[test]
fn paint_only_mark_sets_needs_paint_without_rebuild_or_layout() {
    // B8: a paint-kind dirty mark routes through DirtyRegistry::paint_only,
    // and the reconciler walks the tree tagging needs_paint
    // (+ descendant_needs_paint on ancestors) but does NOT mark
    // needs_rebuild or needs_layout. The retained primitive cache then
    // invalidates the affected element without the reconciler re-running
    // build() or the layout pass.

    let env = Environment::new();
    let dirty_registry = Arc::new(crate::reactive::DirtyRegistry::new());
    let mut build_ctx = BuildContext::with_dirty_registry(&env, dirty_registry.clone());
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let id = ElementId::new();
    let view = ReactiveView {
        value: 1,
        id: Some(id),
    };
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
    // Second reconcile clears the initial-build rebuild flag.
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
    reconciler.clear_needs_layout();
    // Force the element fully clean (any_dirty only checks rebuild;
    // needs_layout/needs_paint remain from the initial build because no
    // layout/paint pass has run in this test).
    if let Some(root) = reconciler.root_mut()
        && let Some(flags) = root.dirty_flags_mut()
    {
        flags.clear_all();
    }
    assert!(reconciler.root().unwrap().dirty_flags().is_clean());

    // Paint-only mark: skips rebuild + layout.
    dirty_registry.mark_dirty_with_kind(id, DirtyKind::Paint);
    assert!(dirty_registry.has_dirty());

    // Reconcile observes only the paint-only set; the dirty-skip check
    // sees a rebuild-clean root and short-circuits the build pass.
    let view2 = ReactiveView {
        value: 999,
        id: Some(id),
    };
    let changed = reconciler.reconcile(&view2, &mut build_ctx, &mut mount_ctx);
    assert!(
        !changed,
        "paint-only mark should not trigger a rebuild — the element is rebuild-clean"
    );

    // The drained registry is empty.
    assert!(!dirty_registry.has_dirty());

    // The element's flags carry needs_paint but NOT needs_rebuild /
    // needs_layout — the conservative chain was skipped.
    let root = reconciler.root().unwrap();
    let flags = root.dirty_flags();
    assert!(flags.needs_paint(), "needs_paint should be set");
    assert!(
        !flags.rebuild_needed(),
        "paint-only mark must NOT set needs_rebuild"
    );
    assert!(
        !flags.needs_layout(),
        "paint-only mark must NOT set needs_layout"
    );

    // The view's value was NOT applied (rebuild was skipped).
    let elem = root.as_any().downcast_ref::<ReactiveElement>().unwrap();
    assert_eq!(
        elem.value, 1,
        "paint-only mark must not propagate view data — that's what rebuild does"
    );
}
