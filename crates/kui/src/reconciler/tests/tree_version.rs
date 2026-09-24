//! `Reconciler::tree_version()` monotonicity tests.
//!
//! Foundation for Phase 1.2 (spatial-index cache) and Phase 1.3
//! (dirty-path cache): both will gate their per-frame rebuild on
//! whether this counter advanced since the last cached snapshot.

use super::support::*;

#[test]
fn tree_version_bumps_on_initial_mount() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    // No root yet: counter still at its initial value.
    let before = reconciler.structural_version();
    assert_eq!(before, 0);

    reconciler.reconcile(&Empty, &mut build_ctx, &mut mount_ctx);

    let after = reconciler.structural_version();
    assert!(
        after > before,
        "tree_version should advance on the first mount (before = {before}, after = {after})"
    );
}

#[test]
fn tree_version_stable_on_clean_rebuild() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    // Initial mount.
    reconciler.reconcile(&Empty, &mut build_ctx, &mut mount_ctx);
    let after_mount = reconciler.structural_version();

    // Empty has dirty tracking and `rebuild` clears its flag, so the
    // second reconcile takes the dirty-skip fast path and must NOT
    // bump the counter.
    reconciler.reconcile(&Empty, &mut build_ctx, &mut mount_ctx);
    assert_eq!(
        reconciler.structural_version(),
        after_mount,
        "tree_version must not advance when a rebuild is dirty-skipped"
    );

    // A third clean reconcile is still stable.
    reconciler.reconcile(&Empty, &mut build_ctx, &mut mount_ctx);
    assert_eq!(reconciler.structural_version(), after_mount);
}

#[test]
fn tree_version_bumps_on_child_insert() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    // Mount a parent with no child. `ForwardingParentView::rebuild`
    // mutates its `children` vec when `show_child` flips.
    let initial_child = RawLifecycleView::new(1, mount_count.clone(), unmount_count.clone());
    let initial = ForwardingParentView::new(false, initial_child);
    reconciler.reconcile(&initial, &mut build_ctx, &mut mount_ctx);
    let after_mount = reconciler.structural_version();

    // Flip to show_child = true: a new child element is pushed into the
    // parent's children vec. `ForwardingParentView::rebuild` returns
    // `true` for show_child change, which the reconciler reads as a
    // topology mutation and must bump on.
    let next_child = RawLifecycleView::new(2, mount_count.clone(), unmount_count.clone());
    let next = ForwardingParentView::new(true, next_child);
    reconciler.reconcile(&next, &mut build_ctx, &mut mount_ctx);

    assert!(
        reconciler.structural_version() > after_mount,
        "tree_version must advance when a child is inserted into the tree (before = {after_mount}, after = {})",
        reconciler.structural_version()
    );
}

/// Audit G1 step 2: a structural change DEEP in the tree (3 levels
/// down, type switch in a nested dynamic child list) must bump
/// `structural_version`, even though no ancestor's own child slots
/// changed. Containers reconcile children through the rich
/// [`Reconciler::reconcile_any_with_outcome`] and must MERGE the child
/// outcomes upward — flattening to a bool (the pre-G1 behavior) lets
/// the deep `StructureChanged` decay to `ContentChanged` at the first
/// stack, leaving the topology-keyed hit-test / dirty-path caches
/// trusting paths that the replacement just invalidated.
#[test]
fn structural_version_bumps_on_deep_child_type_switch() {
    use crate::component::layout::VStack;
    use crate::component::primitives::TextView;

    fn tree(leaf_is_text: bool) -> impl View {
        // Depth 0: VStack root
        //   Depth 1: VStack
        //     Depth 2: VStack with a dynamic child list
        //       Depth 3: leaf whose TYPE switches
        let leaf: Box<dyn AnyView> = if leaf_is_text {
            Box::new(TextView::new("deep"))
        } else {
            Box::new(RectView::new())
        };
        VStack::new((VStack::new((VStack::new(vec![leaf]),)),))
    }

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    reconciler.reconcile(&tree(true), &mut build_ctx, &mut mount_ctx);
    let after_mount = reconciler.structural_version();

    // Rebuild with the SAME shape: no bump (sanity that the fixture
    // alone doesn't escalate).
    reconciler.force_full_tree_reconcile();
    reconciler.reconcile(&tree(true), &mut build_ctx, &mut mount_ctx);
    assert_eq!(
        reconciler.structural_version(),
        after_mount,
        "a no-op rebuild of the nested stacks must not bump structural_version"
    );

    // Switch the depth-3 leaf's type: a true topology mutation.
    reconciler.force_full_tree_reconcile();
    reconciler.reconcile(&tree(false), &mut build_ctx, &mut mount_ctx);
    assert!(
        reconciler.structural_version() > after_mount,
        "a type switch 3 levels down must bump structural_version (before = \
         {after_mount}, after = {}); the deep StructureChanged outcome was \
         flattened to a bool somewhere on the way to the root",
        reconciler.structural_version()
    );
}

/// Audit G1 step 3: wrapper views must DELEGATE their child's outcome
/// instead of inheriting the conservative `from_bool_conservative`
/// default (any change → StructureChanged). A content-only change under
/// a `Frame` root must keep `structural_version` pinned — the
/// conservative default forced a full relayout + topology-cache
/// teardown on every frame for any tree rooted in a wrapper.
#[test]
fn structural_version_pinned_on_content_change_under_frame_root() {
    use crate::component::LayoutModifiers;
    use crate::component::primitives::TextView;

    fn tree(n: u32) -> impl View {
        // Frame root wrapping a Padding-wrapped VStack with a text leaf
        // whose CONTENT changes; the tree SHAPE never does.
        crate::component::layout::VStack::new((TextView::new(format!("tick {n}")),))
            .padding(4.0)
            .frame_size(200.0, 100.0)
    }

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    reconciler.reconcile(&tree(0), &mut build_ctx, &mut mount_ctx);
    let after_mount = reconciler.structural_version();
    let content_after_mount = reconciler.content_version();

    // Content-only change: text string ticks, shape unchanged.
    reconciler.force_full_tree_reconcile();
    reconciler.reconcile(&tree(1), &mut build_ctx, &mut mount_ctx);

    assert!(
        reconciler.content_version() > content_after_mount,
        "sanity: the content tick must register as a change at all"
    );
    assert_eq!(
        reconciler.structural_version(),
        after_mount,
        "a content-only change under a Frame/Padding root must NOT bump \
         structural_version; the wrapper's conservative bool default is \
         reporting StructureChanged for a pure text rewrite, tearing down \
         the topology-keyed caches every frame (audit G1 step 3)"
    );
}

/// Audit G1 residual: `FlexItem` reconciles a child but inherited the
/// conservative `from_bool_conservative` default — every content tick
/// under a flex child (the dashboard-common case) escalated to
/// `StructureChanged`, forfeiting ADR-021 topology-cache retention.
#[test]
fn structural_version_pinned_on_content_change_under_flex_item() {
    use crate::component::LayoutModifiers;
    use crate::component::layout::Flex;
    use crate::component::primitives::TextView;

    fn tree(n: u32) -> impl View {
        // Flex root with a FlexItem-wrapped text leaf whose CONTENT
        // changes; the tree SHAPE never does.
        Flex::new((TextView::new(format!("tick {n}")).flex_grow(1.0),))
    }

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    reconciler.reconcile(&tree(0), &mut build_ctx, &mut mount_ctx);
    let after_mount = reconciler.structural_version();
    let content_after_mount = reconciler.content_version();

    reconciler.force_full_tree_reconcile();
    reconciler.reconcile(&tree(1), &mut build_ctx, &mut mount_ctx);

    assert!(
        reconciler.content_version() > content_after_mount,
        "sanity: the content tick must register as a change at all"
    );
    assert_eq!(
        reconciler.structural_version(),
        after_mount,
        "a content-only change under a FlexItem must NOT bump \
         structural_version; FlexItem's conservative bool default is \
         reporting StructureChanged for a pure text rewrite (audit G1 \
         residual)"
    );
}

/// Audit G1 residual: `ResponsiveFlexItem`, same conservative-default
/// escalation as [`structural_version_pinned_on_content_change_under_flex_item`].
#[test]
fn structural_version_pinned_on_content_change_under_responsive_flex_item() {
    use crate::component::LayoutModifiers;
    use crate::component::layout::Flex;
    use crate::component::primitives::TextView;
    use crate::layout::FlexItemStyle;
    use crate::responsive::Responsive;

    fn tree(n: u32) -> impl View {
        Flex::new((TextView::new(format!("tick {n}"))
            .flex_responsive(Responsive::new(FlexItemStyle::default().grow(1.0))),))
    }

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    reconciler.reconcile(&tree(0), &mut build_ctx, &mut mount_ctx);
    let after_mount = reconciler.structural_version();
    let content_after_mount = reconciler.content_version();

    reconciler.force_full_tree_reconcile();
    reconciler.reconcile(&tree(1), &mut build_ctx, &mut mount_ctx);

    assert!(
        reconciler.content_version() > content_after_mount,
        "sanity: the content tick must register as a change at all"
    );
    assert_eq!(
        reconciler.structural_version(),
        after_mount,
        "a content-only change under a ResponsiveFlexItem must NOT bump \
         structural_version (audit G1 residual)"
    );
}

/// Audit G1 residual: `LazyVStack::reconcile_retained_rows` flattened
/// each row's [`RebuildOutcome`] to a bool, so a row-INTERNAL type
/// switch on a same-length item update (every rendered row retained,
/// reconciled in place) decayed to `ContentChanged` — the
/// topology-keyed hit-test / dirty-path caches kept trusting paths the
/// replacement just invalidated.
#[test]
fn structural_version_bumps_on_lazy_vstack_row_internal_type_switch() {
    use crate::animation::Transaction;
    use crate::component::layout::VStack;
    use crate::component::primitives::TextView;
    use crate::composites::LazyVStack;
    use crate::layout::LayoutOwner;

    const ITEM_HEIGHT: f32 = 32.0;

    /// Row with a fixed top-level type (the `view_fn` contract) whose
    /// INTERNAL child type switches with the item value.
    type RowView = VStack<Vec<Box<dyn AnyView>>>;
    type RowStack = LazyVStack<i32, RowView, fn(&i32) -> RowView>;

    fn row_view(item: &i32) -> RowView {
        let leaf: Box<dyn AnyView> = if *item < 1000 {
            Box::new(TextView::new(format!("row {item}")))
        } else {
            Box::new(RectView::new())
        };
        VStack::new(vec![leaf])
    }

    fn stack(items: Vec<i32>) -> RowStack {
        LazyVStack::new(items, ITEM_HEIGHT, row_view as fn(&i32) -> RowView)
    }

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    reconciler.reconcile(&stack((0..5).collect()), &mut build_ctx, &mut mount_ctx);

    // One bounded layout pass so the lazy windowing renders the rows
    // (rebuild alone never materializes them).
    {
        let root = reconciler.root_mut().expect("root mounted");
        let element = root
            .as_any_mut()
            .downcast_mut::<<RowStack as View>::Element>()
            .expect("root is the LazyVStack element");
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            element,
            BoxConstraints::tight(Size::new(200.0, 5.0 * ITEM_HEIGHT)),
            &mut layout_ctx,
        );
    }
    let after_layout = reconciler.structural_version();

    // Same-length item update: every retained row's internal leaf
    // switches TextView -> RectView. A true topology mutation inside
    // every visible row.
    reconciler.force_full_tree_reconcile();
    reconciler.reconcile(
        &stack((0..5).map(|v| v + 1000).collect()),
        &mut build_ctx,
        &mut mount_ctx,
    );

    assert!(
        reconciler.structural_version() > after_layout,
        "a row-internal type switch on a same-length item update must bump \
         structural_version (before = {after_layout}, after = {}); \
         reconcile_retained_rows flattened the row outcome to a bool",
        reconciler.structural_version()
    );
}

#[test]
fn tree_version_bumps_on_child_remove() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    // Mount a parent with a child present.
    let initial_child = RawLifecycleView::new(1, mount_count.clone(), unmount_count.clone());
    let initial = ForwardingParentView::new(true, initial_child);
    reconciler.reconcile(&initial, &mut build_ctx, &mut mount_ctx);
    let after_mount = reconciler.structural_version();

    // Flip to show_child = false: the child element is popped + unmounted
    // inside `ForwardingParentView::rebuild`, which returns `true`.
    let next_child = RawLifecycleView::new(2, mount_count.clone(), unmount_count.clone());
    let next = ForwardingParentView::new(false, next_child);
    reconciler.reconcile(&next, &mut build_ctx, &mut mount_ctx);

    assert!(
        reconciler.structural_version() > after_mount,
        "tree_version must advance when a child is removed from the tree (before = {after_mount}, after = {})",
        reconciler.structural_version()
    );
    // And sanity: the child really did get unmounted.
    assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
}
