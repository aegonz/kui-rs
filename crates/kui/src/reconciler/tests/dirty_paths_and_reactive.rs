//! Dirty-path index, subscriptions, reactive root visits.

use super::support::*;

#[test]
fn test_reconcile_any_sets_current_element_id() {
    // Test that reconcile_any sets current_element_id in BuildContext.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    // Build element with ID
    let id = ElementId::new();
    let view = ReactiveView {
        value: 1,
        id: Some(id),
    };
    let mut element = ElementNode::new(view.build(&mut ctx));

    // Verify element has ID
    assert_eq!(element.element_id(), id);

    // Set needs_rebuild so reconcile_any doesn't skip
    if let Some(flags) = element.dirty_flags_mut() {
        flags.mark_rebuild();
    }

    // reconcile_any should set current_element_id to the element's ID
    // We can't directly test ctx.current_element_id() after reconcile_any
    // because it restores the previous value, but we verify the mechanism works
    // by confirming the rebuild actually happens
    let view2 = ReactiveView {
        value: 2,
        id: Some(id),
    };
    let (changed, type_matched) = Reconciler::reconcile_any(&view2, element.as_mut(), &mut ctx);

    assert!(type_matched);
    assert!(changed);

    let elem = element.as_any().downcast_ref::<ReactiveElement>().unwrap();
    assert_eq!(elem.value, 2);
}

#[test]
fn test_mark_dirty_in_tree_only_marks_matching_ids() {
    // Test that mark_dirty_in_tree only marks elements with matching IDs.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    // Build a tree with multiple elements (using VStack)
    use crate::component::VStack;

    let id1 = ElementId::new();
    let id2 = ElementId::new();

    // Build tree
    let view = VStack::new((
        ReactiveView {
            value: 1,
            id: Some(id1),
        },
        ReactiveView {
            value: 2,
            id: Some(id2),
        },
    ));
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);

    // Clear all dirty flags by doing another reconcile
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);

    // Only mark id1 dirty
    let mut dirty_set = FxHashSet::default();
    dirty_set.insert(id1);
    reconciler.mark_dirty_from_set(&dirty_set);

    // Check that only the first child is dirty
    let root = reconciler.root().unwrap();
    let children = root.children();

    // Root can answer this in O(1) via its cached descendant-dirty bit.
    assert!(root.any_dirty());
    // First child (id1) should be dirty
    assert!(children[0].any_dirty());
    // Second child (id2) should still be clean
    assert!(!children[1].any_dirty());
}

#[test]
fn dirty_path_miss_falls_back_after_structural_churn() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    use crate::component::VStack;

    let id1 = ElementId::new();
    let id2 = ElementId::new();
    let view = VStack::new((
        ReactiveView {
            value: 1,
            id: Some(id1),
        },
        ReactiveView {
            value: 2,
            id: Some(id2),
        },
    ));
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);

    // Simulate structural churn between index rebuilds. The stale index still
    // points id1 at child 0, but id1 now lives at child 1.
    reconciler.root_mut().unwrap().children_mut().swap(0, 1);

    let mut dirty_set = FxHashSet::default();
    dirty_set.insert(id1);
    reconciler.mark_dirty_from_set(&dirty_set);

    let root = reconciler.root().unwrap();
    let children = root.children();
    assert!(!children[0].any_dirty());
    assert!(children[1].any_dirty());
    assert!(root.any_dirty());
}

#[test]
fn absent_dirty_id_does_not_rebuild_path_index() {
    // A dirty id that is NOT in the element tree — the view-factory id
    // and any dead subscriber id (async write to an unmounted element)
    // have this shape — can never be found by the dirty-path index, so
    // its miss must NOT invalidate + re-collect the index. Rebuilding
    // cannot help: the collect walk would not index the absent id
    // either, so the pre-fix behavior paid a full-tree walk PLUS one
    // Arc allocation per element on EVERY frame such an id was marked
    // (audit G5).
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    use crate::component::VStack;

    let id1 = ElementId::new();
    let id2 = ElementId::new();
    let view = VStack::new((
        ReactiveView {
            value: 1,
            id: Some(id1),
        },
        ReactiveView {
            value: 2,
            id: Some(id2),
        },
    ));
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);

    // Warm the index with one in-tree mark so it is non-empty.
    let mut warm = FxHashSet::default();
    warm.insert(id1);
    reconciler.mark_dirty_from_set(&warm);
    let rebuilds_before = reconciler.dirty_path_rebuild_invocations();

    // Mark an id that exists nowhere in the tree (factory-id shape).
    let mut dirty_set = FxHashSet::default();
    dirty_set.insert(ElementId::new());
    reconciler.mark_dirty_from_set(&dirty_set);

    let rebuilds_after = reconciler.dirty_path_rebuild_invocations();
    assert_eq!(
        rebuilds_after - rebuilds_before,
        0,
        "an absent dirty id must not rebuild the dirty-path index \
         (before = {rebuilds_before}, after = {rebuilds_after}); a rebuild \
         can never index an id that is not in the tree, so it is pure waste"
    );
}

#[test]
fn absent_dirty_id_mark_stays_within_alloc_budget() {
    // Allocation twin of `absent_dirty_id_does_not_rebuild_path_index`
    // (audit G5, measured via the live audit-E7 counting allocator):
    // marking an absent id over an N-element tree must not pay the
    // O(N) per-element `Arc<[usize]>` re-collect — the ~313
    // allocs/frame the dirty-path cache exists to save on
    // chart_replay_spy_baseline.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    use crate::component::{AnyView, VStack};

    const CHILDREN: usize = 100;
    let children: Vec<Box<dyn AnyView>> = (0..CHILDREN)
        .map(|_| {
            Box::new(ReactiveView {
                value: 1,
                id: Some(ElementId::new()),
            }) as Box<dyn AnyView>
        })
        .collect();
    let view = VStack::new(children);
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);

    // Warm the index (and the report scratch) with one absent-id mark so
    // the measured pass observes steady-state capacities only.
    let mut dirty_set = FxHashSet::default();
    dirty_set.insert(ElementId::new());
    reconciler.mark_dirty_from_set(&dirty_set);

    let mut dirty_set = FxHashSet::default();
    dirty_set.insert(ElementId::new());
    let before = crate::alloc_counter::AllocSnapshot::current_thread();
    reconciler.mark_dirty_from_set(&dirty_set);
    let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

    // Budget: well below one allocation per element. The mark walk
    // itself is alloc-free; only the miss report's small set may
    // allocate. Pre-fix this paid ≥ CHILDREN Arc allocations for the
    // index re-collect.
    let budget = CHILDREN / 4;
    assert!(
        delta.allocs <= budget,
        "marking one absent id over a {CHILDREN}-child tree must not \
         re-collect the dirty-path index (one Arc per element); budget \
         {budget} allocs, got {}",
        delta.allocs,
    );
}

#[test]
fn stale_path_miss_with_live_id_still_rebuilds_index() {
    // Counterpart guard for audit G5: when a missed id IS in the tree
    // (the index is genuinely stale — the entry points at the wrong
    // position), the fallback must still invalidate + rebuild the
    // index so the next mark hits. The absent-id skip must not be
    // over-broad.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    use crate::component::VStack;

    let id1 = ElementId::new();
    let id2 = ElementId::new();
    let view = VStack::new((
        ReactiveView {
            value: 1,
            id: Some(id1),
        },
        ReactiveView {
            value: 2,
            id: Some(id2),
        },
    ));
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);
    reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);

    // Warm the index, then shift topology underneath it without a
    // structural_version bump (the defensive case the fallback exists for).
    let mut warm = FxHashSet::default();
    warm.insert(id1);
    reconciler.mark_dirty_from_set(&warm);
    reconciler.root_mut().unwrap().children_mut().swap(0, 1);

    let rebuilds_before = reconciler.dirty_path_rebuild_invocations();
    let mut dirty_set = FxHashSet::default();
    dirty_set.insert(id1);
    reconciler.mark_dirty_from_set(&dirty_set);
    let rebuilds_after = reconciler.dirty_path_rebuild_invocations();

    assert_eq!(
        rebuilds_after - rebuilds_before,
        1,
        "a missed id that IS in the tree means the index is stale and \
         must be re-collected exactly once"
    );

    // And the rebuilt index must hit cleanly on the next mark.
    let mut dirty_set = FxHashSet::default();
    dirty_set.insert(id1);
    reconciler.mark_dirty_from_set(&dirty_set);
    assert_eq!(
        reconciler.dirty_path_rebuild_invocations(),
        rebuilds_after,
        "the re-collected index must serve the next mark without another rebuild"
    );
}

#[test]
fn test_subscriptions_established_on_initial_build() {
    // Test that subscriptions are established during build_root via the
    // immediate rebuild pass, so state changes before first reconcile work.
    use crate::state::Observable;

    let env = Environment::new();
    let h = crate::test_redraw::test_redraw_harness();
    let dirty_registry = h.registry.clone();
    let mut build_ctx = BuildContext::with_dirty_registry(&env, dirty_registry.clone());
    build_ctx.set_redraw_signal(Some(h.signal));
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    // Create a view that reads from Observable during build/rebuild.
    // The element's id is allocated by `ElementId::new()` inside
    // `View::build`, which transparently adopts the id the framework's
    // `build_any` trampoline pre-allocated for this element via the
    // `PENDING_BUILD_ID` thread-local — so observable subscriptions and
    // the element's id are consistent without the test threading an id
    // through manually.
    let state = Observable::new(42);

    struct SubscribingView {
        state: Observable<i32>,
    }

    struct SubscribingElement {
        id: ElementId,
        value: i32,
        dirty: crate::component::DirtyFlags,
        _lease: crate::reactive::dependency::DependencyLease,
    }

    impl Element for SubscribingElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }
        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}
        fn element_id(&self) -> ElementId {
            self.id
        }
        fn dirty_flags(&self) -> crate::component::DirtyFlags {
            self.dirty
        }
        fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::DirtyFlags> {
            Some(&mut self.dirty)
        }
    }

    impl View for SubscribingView {
        type Element = SubscribingElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            // Single-phase mount: the framework's
            // `<V: View as AnyView>::build_any` trampoline sets
            // `current_element_id` (and stashes the same id on the
            // `PENDING_BUILD_ID` thread-local) before this `View::build`
            // runs, so the direct dependency lease targets the correct id and
            // `ElementId::new()` consumes the same id for the element. No
            // second-pass subscription rebuild is needed.
            let id = ElementId::new();
            let registry = ctx
                .dirty_registry()
                .expect("subscribing fixture requires a dirty registry");
            let (value, lease) = self.state.subscribe_dependency_and_snapshot(
                crate::reactive::dependency::SubscriberTarget::new(
                    id,
                    Arc::downgrade(registry),
                    crate::component::DirtyKind::Rebuild,
                ),
            );
            SubscribingElement {
                id,
                value,
                dirty: crate::component::DirtyFlags::needs_rebuild(),
                _lease: lease,
            }
        }

        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            let new_value = self.state.peek();
            let changed = element.value != new_value;
            element.value = new_value;
            changed
        }
    }

    let view = SubscribingView {
        state: state.clone(),
    };

    // First reconcile - builds element AND calls rebuild to establish subscriptions
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);

    // Verify element has the correct value (rebuild was called)
    let root = reconciler.root().unwrap();
    let elem = root.as_any().downcast_ref::<SubscribingElement>().unwrap();
    assert_eq!(elem.value, 42);

    // Verify subscription was established - check subscriber count
    assert_eq!(state.subscriber_count(), 1);

    // Verify element is clean (dirty flag was cleared after establish_subscriptions)
    assert!(!root.any_dirty());

    // Now change state - should mark element dirty via registry
    state.set(100);

    // Verify element ID was added to dirty registry
    assert!(dirty_registry.has_dirty());

    // Next reconcile should pick up the change
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);

    // Verify element was rebuilt with new value
    let root = reconciler.root().unwrap();
    let elem = root.as_any().downcast_ref::<SubscribingElement>().unwrap();
    assert_eq!(elem.value, 100);
}

// An element that keeps no dirty flags has no flag for a mark to set, and
// needs none: it is rebuilt whenever a pass reaches it. What the mark owes is
// the aggregate on the path above the element, or its clean ancestors skip
// the pass and the rebuild the mark asked for never runs. The subtree below
// the element is left unmarked.
#[test]
fn a_rebuild_mark_on_an_element_without_dirty_flags_reaches_it() {
    use crate::component::VStack;

    for stale_path in [false, true] {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let mut mount_ctx = test_mount_context();
        let mut reconciler = Reconciler::for_test_only();

        let id = ElementId::new();
        let rebuilds = Arc::new(AtomicU32::new(0));
        let view = VStack::new((
            ReactiveView { value: 1, id: None },
            FlaglessView {
                id,
                rebuilds: Arc::clone(&rebuilds),
            },
        ));
        reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);
        reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);
        let settled = rebuilds.load(Ordering::Relaxed);
        reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);
        assert_eq!(rebuilds.load(Ordering::Relaxed), settled, "a clean tree");

        if stale_path {
            // The index still points the id at child 1; it now lives at 0.
            reconciler.root_mut().unwrap().children_mut().swap(0, 1);
        }
        let mut marked = FxHashSet::default();
        marked.insert(id);
        let index_rebuilds = reconciler.dirty_path_rebuild_invocations();
        reconciler.mark_dirty_from_set(&marked);
        let root = reconciler.root().unwrap();
        assert!(
            root.dirty_flags().descendant_dirty(),
            "stale path: {stale_path}"
        );
        let target = &root.children()[usize::from(!stale_path)];
        assert_eq!(target.element_id(), id);
        assert!(
            !target.children()[0].any_dirty(),
            "stale path: {stale_path}"
        );
        if stale_path {
            continue;
        }
        assert_eq!(
            reconciler.dirty_path_rebuild_invocations(),
            index_rebuilds,
            "the cached path serves the mark"
        );

        reconciler.reconcile(&view, &mut ctx, &mut mount_ctx);
        assert_eq!(rebuilds.load(Ordering::Relaxed), settled + 1);
        assert!(!reconciler.root().unwrap().any_dirty());
    }
}

// ========================================================================
// Reactive root (overlay-shaped) integration tests
// ========================================================================

/// A `ReactiveRoot` host that owns one element tree off the main reconciler
/// root. Mirrors the shape of `OverlayManager` for testing purposes: holds
/// elements that aren't reachable from `Reconciler::root` but whose IDs
/// still appear in the shared dirty registry when bindings change.
struct OverlayLikeHost {
    element: ElementNode,
}

impl OverlayLikeHost {
    fn new(element: ElementNode) -> Self {
        Self { element }
    }

    fn element(&self) -> &dyn crate::component::AnyElement {
        self.element.as_ref()
    }
}

impl ReactiveRoot for OverlayLikeHost {
    fn visit_reactive_roots_mut(
        &mut self,
        visitor: &mut dyn FnMut(&mut dyn crate::component::AnyElement),
    ) {
        visitor(self.element.as_mut());
    }
}

#[test]
fn binding_change_in_modal_marks_modal_dirty_without_workaround() {
    // Regression test for the modal-cursor bug: when a binding subscribed by
    // a *view factory* mutates, the dirty ID lands in the shared registry.
    // The reconciler's main tree obviously sees the mark, but element trees
    // owned by overlays/portals/floating panels live off `Reconciler::root`.
    //
    // This test exercises the post-fix invariant: when the host implements
    // `ReactiveRoot`, the registry-driven mark reaches the off-tree element
    // *without* the caller needing to call `Reconciler::mark_tree_dirty` as a
    // workaround. (The original fix was an unconditional `mark_tree_dirty`
    // on every overlay update — Phase 1.1 replaced that with this seam.)
    let env = Environment::new();
    let dirty_registry = Arc::new(crate::reactive::DirtyRegistry::new());
    let mut build_ctx = BuildContext::with_dirty_registry(&env, dirty_registry.clone());
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    // Set up a main tree (whatever — it just has to exist so reconcile()
    // exercises the full code path).
    let main_view = Empty;
    reconciler.reconcile(&main_view, &mut build_ctx, &mut mount_ctx);

    // Set up an overlay-like host owning a tracked element with a known ID.
    let overlay_id = ElementId::new();
    let overlay_view = ReactiveView {
        value: 1,
        id: Some(overlay_id),
    };
    let overlay_element = ElementNode::new(overlay_view.build(&mut build_ctx));
    let mut host = OverlayLikeHost::new(overlay_element);

    // Drive the registry from the binding side: a state write only knows the
    // factory/element ID, not which tree it lives in.
    dirty_registry.mark_dirty(overlay_id);

    // Reconcile the main tree, registering the overlay-like host as an
    // auxiliary reactive root. Without Phase 1.1's fix, the main-tree-only
    // walker would never reach the overlay element here.
    let main_view_again = Empty;
    let mut roots: [&mut dyn ReactiveRoot; 1] = [&mut host];
    reconciler.reconcile_with_reactive_roots(
        &main_view_again,
        &mut build_ctx,
        &mut mount_ctx,
        &mut roots,
    );

    // The overlay element must have its rebuild flag set even though it's
    // not reachable from `reconciler.root`.
    let element_in_host = host.element();
    let elem = element_in_host
        .as_any()
        .downcast_ref::<ReactiveElement>()
        .unwrap();
    assert!(
        elem.dirty.rebuild_needed(),
        "overlay element should be marked needs_rebuild after binding mutation"
    );
}

#[test]
fn reactive_root_visit_does_not_touch_unrelated_elements() {
    // The walker should only mark the IDs that actually appeared in the
    // dirty set. Other elements in the auxiliary tree must stay clean so the
    // skip optimisation continues to work for unrelated subtrees.
    let env = Environment::new();
    let dirty_registry = Arc::new(crate::reactive::DirtyRegistry::new());
    let mut build_ctx = BuildContext::with_dirty_registry(&env, dirty_registry.clone());
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let main_view = Empty;
    reconciler.reconcile(&main_view, &mut build_ctx, &mut mount_ctx);

    // Two overlay elements, only one of which gets a dirty mark.
    let dirty_id = ElementId::new();
    let clean_id = ElementId::new();
    let dirty_element = ElementNode::new(
        ReactiveView {
            value: 1,
            id: Some(dirty_id),
        }
        .build(&mut build_ctx),
    );
    let clean_element = ElementNode::new(
        ReactiveView {
            value: 1,
            id: Some(clean_id),
        }
        .build(&mut build_ctx),
    );

    // Each is hosted by its own ReactiveRoot — same shape as overlays
    // tracked individually.
    let mut dirty_host = OverlayLikeHost::new(dirty_element);
    let mut clean_host = OverlayLikeHost::new(clean_element);

    // Clear the initial dirty flag so the assertion is meaningful.
    dirty_host.element.dirty_flags_mut().unwrap().clear_all();
    clean_host.element.dirty_flags_mut().unwrap().clear_all();

    dirty_registry.mark_dirty(dirty_id);

    let main_view_again = Empty;
    let mut roots: [&mut dyn ReactiveRoot; 2] = [&mut dirty_host, &mut clean_host];
    reconciler.reconcile_with_reactive_roots(
        &main_view_again,
        &mut build_ctx,
        &mut mount_ctx,
        &mut roots,
    );

    let dirty_elem = dirty_host
        .element()
        .as_any()
        .downcast_ref::<ReactiveElement>()
        .unwrap();
    let clean_elem = clean_host
        .element()
        .as_any()
        .downcast_ref::<ReactiveElement>()
        .unwrap();

    assert!(dirty_elem.dirty.rebuild_needed());
    assert!(
        !clean_elem.dirty.rebuild_needed(),
        "unrelated overlay must remain clean so the dirty-skip optimisation \
         keeps amortising the next reconcile pass"
    );
}

impl Lifecycle for TrackedElement {
    fn on_mount(&mut self, _ctx: &mut MountContext) {
        // Only count first mount (like real elements with needs_mount tracking)
        if self.needs_mount {
            self.mount_count.fetch_add(1, Ordering::SeqCst);
            self.needs_mount = false;
        }
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.unmount_count.fetch_add(1, Ordering::SeqCst);
        self.needs_mount = true; // Need remount after unmount
    }
}

impl Lifecycle for RawLifecycleElement {
    fn on_mount(&mut self, _ctx: &mut MountContext) {
        self.mount_count.fetch_add(1, Ordering::SeqCst);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.unmount_count.fetch_add(1, Ordering::SeqCst);
    }
}

impl Lifecycle for ForwardingParentElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        for child in &mut self.children {
            child.on_mount(ctx);
        }
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        for child in &mut self.children {
            child.on_unmount(_ctx);
        }
    }
}
