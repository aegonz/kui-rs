//! Layout-cache hit/miss, invalidation, `update_layout` change
//! detection, and epsilon-tolerant proposal comparison.

use super::support::*;

#[test]
fn test_stack_layout_cache_hit() {
    // layout-v2: the stack's self-cache fields (last_proposal / cached_size /
    // dirty) are still maintained by `layout` (green-up will remove them once
    // the owner cache fully subsumes them), so this test exercises them as
    // before. Constraints are bridged from the legacy proposal.
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(50.0, 30.0),
        make_fixed_element(60.0, 40.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::vertical(8.0, HorizontalAlignment::Leading),
        children,
    );

    // First layout - cache miss
    let constraints = BoxConstraints::loose(Size::new(100.0, 100.0));
    let size1 = Element::layout(&mut stack, constraints, &mut ctx);

    // Cache should be populated
    assert!(stack.last_proposal.is_some());
    assert!(stack.cached_size.is_some());
    assert!(!stack.dirty.needs_layout());

    // Second layout with same proposal - cache hit
    let size2 = Element::layout(&mut stack, constraints, &mut ctx);

    assert_eq!(size1, size2);
}

#[test]
fn test_stack_layout_cache_miss_different_proposal() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![make_fixed_element(50.0, 30.0)];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Leading),
        children,
    );

    // First layout
    let constraints1 = BoxConstraints::loose(Size::new(100.0, 100.0));
    let _size1 = Element::layout(&mut stack, constraints1, &mut ctx);

    // Second layout with different constraints - cache miss
    let constraints2 = BoxConstraints::loose(Size::new(200.0, 200.0));
    let _size2 = Element::layout(&mut stack, constraints2, &mut ctx);

    // layout-v2: `layout` records the incoming constraints verbatim, so the
    // stored value equals the second call's `constraints2`.
    assert_eq!(stack.last_proposal, Some(constraints2));
}

#[test]
fn stack_layout_cache_miss_reasons_identify_dirty_and_proposal_change() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![make_fixed_element(50.0, 30.0)];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Leading),
        children,
    );
    let constraints1 = BoxConstraints::loose(Size::new(100.0, 100.0));
    let _ = Element::layout(&mut stack, constraints1, &mut ctx);
    stack.dirty.mark_layout();

    let reasons =
        stack_layout_cache_miss_reasons(&stack, BoxConstraints::loose(Size::new(120.0, 100.0)));

    assert!(reasons.contains(LayoutCacheMissReason::Dirty));
    assert!(reasons.contains(LayoutCacheMissReason::ProposalChanged));
}

#[test]
fn test_stack_layout_cache_invalidation() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![make_fixed_element(50.0, 30.0)];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Leading),
        children,
    );

    // First layout - populates cache
    let constraints = BoxConstraints::loose(Size::new(100.0, 100.0));
    let _size = Element::layout(&mut stack, constraints, &mut ctx);

    assert!(!stack.dirty.needs_layout());
    assert!(stack.last_proposal.is_some());

    // Invalidate cache
    stack.invalidate_layout();

    assert!(stack.dirty.needs_layout());
    assert!(stack.last_proposal.is_none());
    assert!(stack.cached_size.is_none());
}

#[test]
fn test_stack_update_layout_invalidates_cache() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![make_fixed_element(50.0, 30.0)];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Leading),
        children,
    );

    // First layout - populates cache
    let constraints = BoxConstraints::loose(Size::new(100.0, 100.0));
    let _size = Element::layout(&mut stack, constraints, &mut ctx);

    assert!(!stack.dirty.needs_layout());

    // Update layout with different spacing - should invalidate cache
    let changed = stack.update_layout(StackLayout::vertical(10.0, HorizontalAlignment::Leading));
    assert!(changed);
    assert!(stack.dirty.needs_layout());
}

#[test]
fn update_layout_with_spacing_only_change_preserves_cached_child_sizes() {
    // B6 / ADR-012 fast path: when only `spacing` changes (children
    // and alignment / overflow stay the same), the cached per-child
    // sizes survive `update_layout` and the next layout call re-derives
    // the parent's total without re-measuring children.
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(50.0, 30.0),
        make_fixed_element(60.0, 40.0),
        make_fixed_element(70.0, 20.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::vertical(8.0, HorizontalAlignment::Leading),
        children,
    );

    let constraints = BoxConstraints::loose(Size::new(200.0, 200.0));
    let size_before = Element::layout(&mut stack, constraints, &mut ctx);
    let child_sizes_before = stack.child_sizes.clone();
    let cached_child_sizes_version_before = stack.cached_child_sizes_version;

    // Spacing-only change: alignment and overflow unchanged.
    let changed = stack.update_layout(StackLayout::vertical(20.0, HorizontalAlignment::Leading));
    assert!(changed, "spacing change should report as changed");

    // The narrow invalidation preserved child_sizes (and its version)
    // — the per-child measurements are still valid under the same
    // proposal/alignment/overflow.
    assert_eq!(
        stack.child_sizes, child_sizes_before,
        "spacing-only change must NOT clear cached child_sizes",
    );
    assert_eq!(
        stack.cached_child_sizes_version, cached_child_sizes_version_before,
        "spacing-only change must NOT bump child_sizes version",
    );
    // The total `cached_size` was invalidated (it depends on spacing).
    assert!(stack.cached_size.is_none());
    // The spacing version bumped so the cache check picks up the change.
    assert!(stack.dirty.needs_layout());

    // Re-layout — fast path re-derives total via existing child_sizes.
    let size_after = Element::layout(&mut stack, constraints, &mut ctx);
    let main_before = match stack.layout.axis {
        Axis::Vertical => size_before.height,
        Axis::Horizontal => size_before.width,
    };
    let main_after = match stack.layout.axis {
        Axis::Vertical => size_after.height,
        Axis::Horizontal => size_after.width,
    };
    // Spacing increased by 12px per gap × 2 gaps = 24px on the main axis.
    let main_axis_delta = main_after - main_before;
    assert!(
        (main_axis_delta - 24.0).abs() < 0.001,
        "spacing change 8→20 with 3 children should add 24px on the main axis; got {main_axis_delta}",
    );
    // Cache rebuilt from the fast path: child_sizes still intact.
    assert_eq!(
        stack.child_sizes, child_sizes_before,
        "fast path must not re-measure children",
    );
}

#[test]
fn update_layout_with_alignment_change_triggers_full_invalidation() {
    // Alignment changes can affect child sizes via Fill semantics, so
    // they trigger the kitchen-sink invalidator and clear child_sizes.
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![make_fixed_element(50.0, 30.0)];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Leading),
        children,
    );
    let constraints = BoxConstraints::loose(Size::new(100.0, 100.0));
    let _ = Element::layout(&mut stack, constraints, &mut ctx);
    assert!(!stack.child_sizes.is_empty());
    let cached_child_sizes_version = stack.cached_child_sizes_version;

    // Alignment change → full invalidation; child_sizes version bumps.
    let changed = stack.update_layout(StackLayout::vertical(0.0, HorizontalAlignment::Center));
    assert!(changed);
    assert!(
        stack.cached_child_sizes_version.is_none()
            || stack.cached_child_sizes_version != cached_child_sizes_version,
        "alignment change must invalidate child_sizes cache version",
    );
    assert!(
        stack.last_proposal.is_none(),
        "alignment change clears proposal"
    );
    assert!(stack.cached_size.is_none());
}

#[test]
fn test_stack_epsilon_comparison() {
    // layout-v2: the epsilon tolerance moved from the stack self-cache into
    // `BoxConstraints` equality (LAYOUT_EPSILON = 0.001, which a 0.0001
    // proposal jitter is well under), so the two near-identical proposals
    // produce epsilon-equal child constraints and the owner cache hits —
    // yielding the same measured size, same as before.
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![make_fixed_element(50.0, 30.0)];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Leading),
        children,
    );

    // First layout
    let constraints1 = BoxConstraints::loose(Size::new(100.0, 100.0));
    let size1 = Element::layout(&mut stack, constraints1, &mut ctx);

    // Second layout with tiny difference (within epsilon) - should still hit cache
    let constraints2 = BoxConstraints::loose(Size::new(100.0 + 0.0001, 100.0 + 0.0001));
    let size2 = Element::layout(&mut stack, constraints2, &mut ctx);

    // Should be the same due to epsilon comparison
    assert_eq!(size1, size2);
}
