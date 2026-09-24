//! Lifecycle mount/wrapper/traversal tests.

use super::support::*;
use crate::component::data::{DynView, ForEach, LifecycleScope};
use crate::component::layout::Frame;
use crate::lifecycle::RuntimeContext;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

#[test]
fn lifecycle_mount_is_one_shot_across_rebuilds() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    let view = RawLifecycleView::new(1, mount_count.clone(), unmount_count.clone());
    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
    assert_eq!(mount_count.load(Ordering::SeqCst), 1);

    for id in 2..=4 {
        let view = RawLifecycleView::new(id, mount_count.clone(), unmount_count.clone());
        reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
    }

    assert_eq!(mount_count.load(Ordering::SeqCst), 1);
    assert_eq!(unmount_count.load(Ordering::SeqCst), 0);
}

#[test]
fn lifecycle_wrapper_prevents_forwarding_container_double_mounts() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));
    let child = RawLifecycleView::new(1, mount_count.clone(), unmount_count.clone());
    let view = ForwardingParentView::new(true, child);

    reconciler.reconcile(&view, &mut build_ctx, &mut mount_ctx);
    reconciler.clear();

    assert_eq!(mount_count.load(Ordering::SeqCst), 1);
    assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
}

#[test]
fn frame_and_dyn_view_wrapped_lifecycle_scope_observes_its_own_id() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let observed = Arc::new(Mutex::new(None));
    let observed_for_mount = Arc::clone(&observed);
    let scope = LifecycleScope::new(Empty).on_mount(move |ctx| {
        *observed_for_mount.lock().unwrap() = ctx.current_element_id();
    });
    let view = Frame::new(DynView::new(Box::new(scope) as Box<dyn AnyView>));
    let mut element = view.build(&mut build_ctx);
    let scope_id = Element::children(&element)[0].as_ref().children()[0]
        .as_ref()
        .element_id();

    Reconciler::mount_tree(&mut element, &mut mount_ctx);

    assert_eq!(
        *observed.lock().unwrap(),
        Some(scope_id),
        "each lifecycle hook must observe its own element id, not an ancestor wrapper id"
    );
}

#[test]
fn mount_context_mount_tree_deep_mounts_once_and_restores_attribution() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let observed = Arc::new(Mutex::new(Vec::new()));

    let observed_by_inner = Arc::clone(&observed);
    let inner = LifecycleScope::new(Empty).on_mount(move |ctx| {
        observed_by_inner
            .lock()
            .unwrap()
            .push(("inner", ctx.current_element_id()));
    });
    let observed_by_outer = Arc::clone(&observed);
    let outer = LifecycleScope::new(inner).on_mount(move |ctx| {
        observed_by_outer
            .lock()
            .unwrap()
            .push(("outer", ctx.current_element_id()));
    });
    let view = Frame::new(DynView::new(Box::new(outer) as Box<dyn AnyView>));
    let mut element = view.build(&mut build_ctx);

    let outer_scope = Element::children(&element)[0].as_ref().children()[0].as_ref();
    let outer_id = outer_scope.element_id();
    let inner_id = outer_scope.children()[0].as_ref().element_id();

    let first_visits = mount_ctx.mount_tree(&mut element);

    assert!(
        first_visits >= 5,
        "the generic mount seam must walk the full nested subtree"
    );
    assert_eq!(
        *observed.lock().unwrap(),
        vec![("outer", Some(outer_id)), ("inner", Some(inner_id))],
        "each nested hook must run once with its own element attribution"
    );
    assert_eq!(
        mount_ctx.current_element_id(),
        None,
        "a top-level mount walk must clear transient attribution"
    );

    let sentinel = ElementId::new();
    assert_eq!(mount_ctx.set_current_element_id(Some(sentinel)), None);
    let second_visits = mount_ctx.mount_tree(&mut element);

    assert_eq!(second_visits, first_visits);
    assert_eq!(
        *observed.lock().unwrap(),
        vec![("outer", Some(outer_id)), ("inner", Some(inner_id))],
        "walking an already-mounted subtree must not repeat lifecycle hooks"
    );
    assert_eq!(
        mount_ctx.current_element_id(),
        Some(sentinel),
        "nested mount callers must regain their prior attribution"
    );
}

#[test]
fn frame_and_dyn_view_single_node_hooks_do_not_recurse_into_children() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mounts = Arc::new(AtomicUsize::new(0));
    let unmounts = Arc::new(AtomicUsize::new(0));
    let scope = || {
        let mounts = Arc::clone(&mounts);
        let unmounts = Arc::clone(&unmounts);
        LifecycleScope::new(Empty)
            .on_mount(move |_| {
                mounts.fetch_add(1, Ordering::SeqCst);
            })
            .on_unmount(move |_| {
                unmounts.fetch_add(1, Ordering::SeqCst);
            })
    };
    let mut frame = Frame::new(scope()).build(&mut build_ctx);
    let mut dynamic = DynView::new(Box::new(scope()) as Box<dyn AnyView>).build(&mut build_ctx);
    let mut mount_ctx = test_mount_context();
    let lifecycle_ctx = LifecycleContext::new(
        Instant::now(),
        RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle()),
    );

    Lifecycle::on_mount(&mut frame, &mut mount_ctx);
    Lifecycle::on_unmount(&mut frame, &lifecycle_ctx);
    Lifecycle::on_mount(&mut dynamic, &mut mount_ctx);
    Lifecycle::on_unmount(&mut dynamic, &lifecycle_ctx);

    assert_eq!(mounts.load(Ordering::SeqCst), 0);
    assert_eq!(unmounts.load(Ordering::SeqCst), 0);
}

struct PruneProbeElement {
    id: ElementId,
    prune_count: Arc<AtomicUsize>,
}

impl Element for PruneProbeElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for PruneProbeElement {
    fn prune_completed_removals(&mut self, _ctx: &LifecycleContext) -> bool {
        self.prune_count.fetch_add(1, Ordering::SeqCst);
        true
    }
}

struct LocalLifecycleParentElement {
    id: ElementId,
    children: Vec<ElementNode>,
}

impl Element for LocalLifecycleParentElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for LocalLifecycleParentElement {}

#[test]
fn framework_pruning_visits_exposed_children_of_local_lifecycle_nodes() {
    let prune_count = Arc::new(AtomicUsize::new(0));
    let child = PruneProbeElement {
        id: ElementId::new(),
        prune_count: Arc::clone(&prune_count),
    };
    let mut parent = LocalLifecycleParentElement {
        id: ElementId::new(),
        children: vec![ElementNode::new(child)],
    };
    let ctx = LifecycleContext::new(
        Instant::now(),
        RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle()),
    );

    assert!(AnyElement::prune_completed_removals(&mut parent, &ctx));
    assert_eq!(prune_count.load(Ordering::SeqCst), 1);
}

/// Item view that allocates element-local state, mirroring any stateful
/// list row (slider, text field, ...). Its element does NOT support
/// removal transitions, so keyed removal unmounts it immediately.
struct StatefulItemView {
    value: u32,
}

struct StatefulItemElement {
    element_id: ElementId,
    value: u32,
}

impl View for StatefulItemView {
    type Element = StatefulItemElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let (_signal, _value) = ctx.element_state(0, || 0_u32);
        StatefulItemElement {
            element_id: ElementId::new(),
            value: self.value,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let (_signal, _value) = ctx.element_state(0, || 0_u32);
        let changed = element.value != self.value;
        element.value = self.value;
        changed
    }
}

impl Element for StatefulItemElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.element_id
    }
}

/// Mid-tree removal must clean `StateStorage`, not just fire `on_unmount`.
/// `ElementId`s are never recycled, so any slot left behind after a keyed
/// removal is a permanent leak (and any exact state-source routes would keep
/// getting dirty-marked forever).
#[test]
fn keyed_list_item_removal_cleans_state_storage() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut mount_ctx = test_mount_context();

    let view = ForEach::new(
        vec![1_u32, 2],
        |&id| id,
        |&id| StatefulItemView { value: id },
    );
    let mut element = view.build(&mut build_ctx);
    Reconciler::mount_tree(&mut element, &mut mount_ctx);

    let removed_id = Element::children(&element)[1].as_element().element_id();
    assert!(
        harness.storage.read().has_state_for(removed_id),
        "precondition: second item's use_state slot exists"
    );

    let view = ForEach::new(vec![1_u32], |&id| id, |&id| StatefulItemView { value: id });
    view.rebuild(&mut element, &mut build_ctx);

    assert!(
        !harness.storage.read().has_state_for(removed_id),
        "removed element's state must be dropped from StateStorage"
    );
}

/// Keyed item that allocates element-local state AND accepts a removal
/// transition, so keyed removal routes through `RetainedRemovals`
/// retention instead of immediate unmount. Completion is controlled by
/// the shared flag so the test decides when each prune fires.
struct TransitionItemView {
    value: u32,
    complete: Arc<AtomicBool>,
}

struct TransitionItemElement {
    element_id: ElementId,
    complete: Arc<AtomicBool>,
}

impl View for TransitionItemView {
    type Element = TransitionItemElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let (_signal, _value) = ctx.element_state(0, || self.value);
        TransitionItemElement {
            element_id: ElementId::new(),
            complete: self.complete.clone(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let (_signal, _value) = ctx.element_state(0, || self.value);
        false
    }
}

impl Element for TransitionItemElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.element_id
    }
}

impl Lifecycle for TransitionItemElement {
    fn begin_removal_transition(
        &mut self,
        _transaction: crate::animation::Transaction,
        _ctx: &LifecycleContext,
    ) -> bool {
        true
    }

    fn removal_transition_complete(&self, _ctx: &LifecycleContext) -> bool {
        self.complete.load(Ordering::SeqCst)
    }
}

/// Removal-transition path: a keyed item that accepts a removal
/// transition is RETAINED by `RetainedRemovals` (state must survive the
/// exit animation), and the eventual `prune_completed` unmount must
/// clean `StateStorage` — both through the prune ctx's storage and,
/// when the prune ctx carries none, through the storage stamped on
/// `RetainedRemovals` at retain time. `ElementId`s are never recycled,
/// so a missed cleanup here is a permanent leak.
#[test]
fn retained_removal_prune_cleans_state_storage() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut mount_ctx = test_mount_context();

    let complete_a = Arc::new(AtomicBool::new(false));
    let complete_b = Arc::new(AtomicBool::new(false));
    let make_view = |items: Vec<u32>| {
        let complete_a = complete_a.clone();
        let complete_b = complete_b.clone();
        ForEach::new(
            items,
            |&id| id,
            move |&id| TransitionItemView {
                value: id,
                complete: if id == 1 {
                    complete_a.clone()
                } else {
                    complete_b.clone()
                },
            },
        )
    };

    let view = make_view(vec![1_u32, 2]);
    let mut element = view.build(&mut build_ctx);
    Reconciler::mount_tree(&mut element, &mut mount_ctx);

    let id_a = Element::children(&element)[0].as_element().element_id();
    let id_b = Element::children(&element)[1].as_element().element_id();
    assert!(harness.storage.read().has_state_for(id_a));
    assert!(harness.storage.read().has_state_for(id_b));

    // Remove both items. Their elements accept the removal transition, so
    // they are RETAINED (mid exit-transition), not unmounted: their state
    // must stay live for the duration of the exit animation.
    let view = make_view(Vec::new());
    view.rebuild(&mut element, &mut build_ctx);
    assert!(Element::children(&element).is_empty());
    assert!(
        harness.storage.read().has_state_for(id_a) && harness.storage.read().has_state_for(id_b),
        "retained exits keep their state until pruned"
    );

    let runtime = RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle());

    // While no exit has completed, a prune is a no-op.
    let storage_ctx = LifecycleContext::new(Instant::now(), runtime.clone())
        .with_state_storage(Some(harness.storage.clone()));
    assert!(!Lifecycle::prune_completed_removals(
        &mut element,
        &storage_ctx
    ));

    // Item A's exit completes; prune with a storage-carrying ctx (the
    // production layout path) must drop its slot.
    complete_a.store(true, Ordering::SeqCst);
    assert!(Lifecycle::prune_completed_removals(
        &mut element,
        &storage_ctx
    ));
    assert!(
        !harness.storage.read().has_state_for(id_a),
        "pruned retained removal must drop its use_state slot \
         (storage-carrying prune ctx)"
    );
    assert!(harness.storage.read().has_state_for(id_b));

    // Item B's exit completes; prune with a storage-FREE ctx — cleanup can
    // only come from the storage stamped on `RetainedRemovals` when the
    // item was retained. This pins the stamp conveyance.
    complete_b.store(true, Ordering::SeqCst);
    let storage_free_ctx = LifecycleContext::new(Instant::now(), runtime);
    assert!(Lifecycle::prune_completed_removals(
        &mut element,
        &storage_free_ctx
    ));
    assert!(
        !harness.storage.read().has_state_for(id_b),
        "pruned retained removal must drop its use_state slot via the \
         storage stamped on RetainedRemovals at retain time"
    );
}

/// Element that records, for each `on_unmount` dispatch, whether the
/// `LifecycleContext` carried the state storage plus the walk timestamp
/// (`animation_time`) it observed.
struct UnmountCtxRecorderElement {
    element_id: ElementId,
    children: Vec<ElementNode>,
    /// One `(saw_storage, animation_time)` entry per `on_unmount`.
    log: Arc<Mutex<Vec<(bool, Instant)>>>,
}

impl Element for UnmountCtxRecorderElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn element_id(&self) -> ElementId {
        self.element_id
    }
}

impl Lifecycle for UnmountCtxRecorderElement {
    fn on_unmount(&mut self, ctx: &LifecycleContext) {
        self.log
            .lock()
            .unwrap()
            .push((ctx.state_storage().is_some(), ctx.animation_time()));
    }
}

/// The blessed unmount walk must dispatch a `LifecycleContext` that
/// carries the storage the walk itself was given — `on_unmount` hooks
/// that tear down nested retained subtrees (overlay layers, retained
/// removals) rely on `ctx.state_storage()` to clean those subtrees'
/// slots. The walk also builds the context once, so every node sees one
/// coherent timestamp.
#[test]
fn unmount_walk_ctx_carries_storage_to_every_on_unmount() {
    let harness = crate::test_redraw::test_redraw_harness();
    let mut mount_ctx = test_mount_context();
    let log = Arc::new(Mutex::new(Vec::new()));

    let child = UnmountCtxRecorderElement {
        element_id: ElementId::new(),
        children: Vec::new(),
        log: log.clone(),
    };
    let mut root = ElementNode::new(UnmountCtxRecorderElement {
        element_id: ElementId::new(),
        children: vec![ElementNode::new(child)],
        log: log.clone(),
    });
    Reconciler::mount_tree(root.as_mut(), &mut mount_ctx);

    let runtime = RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle());
    Reconciler::unmount_tree_with_cleanup(root.as_mut(), Some(&harness.storage), &runtime);

    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2, "child then root must each see on_unmount");
    assert!(
        log.iter().all(|(saw_storage, _)| *saw_storage),
        "every on_unmount dispatched by a storage-carrying unmount walk \
         must observe ctx.state_storage() = Some"
    );
    assert_eq!(
        log[0].1, log[1].1,
        "one walk builds one context — all nodes share one timestamp"
    );
}

#[test]
fn lifecycle_traversal_mounts_children_inserted_after_parent_mount() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    let initial_child = RawLifecycleView::new(1, mount_count.clone(), unmount_count.clone());
    let initial = ForwardingParentView::new(false, initial_child);
    reconciler.reconcile(&initial, &mut build_ctx, &mut mount_ctx);
    assert_eq!(mount_count.load(Ordering::SeqCst), 0);

    let next_child = RawLifecycleView::new(2, mount_count.clone(), unmount_count.clone());
    let next = ForwardingParentView::new(true, next_child);
    reconciler.reconcile(&next, &mut build_ctx, &mut mount_ctx);

    assert_eq!(mount_count.load(Ordering::SeqCst), 1);
    assert_eq!(unmount_count.load(Ordering::SeqCst), 0);
}

// ========================================================================
// Audit G6: the post-reconcile mount walk is gated on structural outcomes
// ========================================================================

/// Leaf view with a precise `rebuild_outcome`: `ContentChanged` when the
/// value moved, `NoChange` otherwise. The legacy bool path would launder
/// a value change into the conservative `StructureChanged`, which is
/// exactly the path the mount-walk gate must NOT take on content frames.
struct ContentLeafView {
    value: i32,
    id: ElementId,
}

struct ContentLeafElement {
    id: ElementId,
    value: i32,
    dirty: crate::component::DirtyFlags,
}

impl View for ContentLeafView {
    type Element = ContentLeafElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ContentLeafElement {
            id: self.id,
            value: self.value,
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        _ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        let changed = element.value != self.value;
        element.value = self.value;
        if changed {
            crate::component::RebuildOutcome::ContentChanged
        } else {
            crate::component::RebuildOutcome::NoChange
        }
    }
}

impl Element for ContentLeafElement {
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

fn content_pair_view(a: i32, b: i32, id_a: ElementId, id_b: ElementId) -> impl AnyView {
    crate::component::VStack::new((
        ContentLeafView { value: a, id: id_a },
        ContentLeafView { value: b, id: id_b },
    ))
}

#[test]
fn content_only_reconcile_skips_the_mount_walk() {
    // A reconcile whose outcome is ContentChanged cannot have created
    // fresh children (G1 made structural outcomes trustworthy), so the
    // post-rebuild mount walk — set_current_element_id + on_mount
    // virtual call + restore per NODE, all no-ops — must not run.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let id_a = ElementId::new();
    let id_b = ElementId::new();
    reconciler.reconcile(
        &content_pair_view(1, 2, id_a, id_b),
        &mut build_ctx,
        &mut mount_ctx,
    );
    reconciler.reconcile(
        &content_pair_view(1, 2, id_a, id_b),
        &mut build_ctx,
        &mut mount_ctx,
    );

    let visits_before = reconciler.mount_walk_visits();
    let structural_before = reconciler.structural_version();

    // Content tick: mark one leaf dirty, rebuild with a new value.
    let mut dirty = FxHashSet::default();
    dirty.insert(id_a);
    reconciler.mark_dirty_from_set(&dirty);
    reconciler.reconcile(
        &content_pair_view(7, 2, id_a, id_b),
        &mut build_ctx,
        &mut mount_ctx,
    );

    assert_eq!(
        reconciler.structural_version(),
        structural_before,
        "precondition: a leaf value tick must be a content-only outcome"
    );
    let visits = reconciler.mount_walk_visits() - visits_before;
    assert_eq!(
        visits, 0,
        "a ContentChanged reconcile visited {visits} nodes in the mount \
         walk; expected 0 — fresh children can only exist after a \
         StructureChanged outcome (audit G6)"
    );
}

#[test]
fn no_change_reconcile_skips_the_mount_walk() {
    // Same gate, NoChange flavor: a dirty-marked frame whose rebuild
    // concludes nothing changed must not walk the tree either.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let id_a = ElementId::new();
    let id_b = ElementId::new();
    reconciler.reconcile(
        &content_pair_view(1, 2, id_a, id_b),
        &mut build_ctx,
        &mut mount_ctx,
    );
    reconciler.reconcile(
        &content_pair_view(1, 2, id_a, id_b),
        &mut build_ctx,
        &mut mount_ctx,
    );

    let visits_before = reconciler.mount_walk_visits();

    // Force the rebuild path without any actual change.
    reconciler.force_full_tree_reconcile();
    reconciler.reconcile(
        &content_pair_view(1, 2, id_a, id_b),
        &mut build_ctx,
        &mut mount_ctx,
    );

    let visits = reconciler.mount_walk_visits() - visits_before;
    assert_eq!(
        visits, 0,
        "a NoChange reconcile visited {visits} nodes in the mount walk; \
         expected 0 (audit G6)"
    );
}

#[test]
fn structural_reconcile_still_runs_the_mount_walk_and_mounts_fresh_children() {
    // Counterpart guard: the gate must not starve the backstop. A child
    // inserted by a rebuild (ForwardingParentView does NOT self-mount —
    // it relies on the post-reconcile walk) must still receive on_mount
    // on the structural frame that created it.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();
    let mut reconciler = Reconciler::for_test_only();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    let initial_child = RawLifecycleView::new(1, mount_count.clone(), unmount_count.clone());
    let initial = ForwardingParentView::new(false, initial_child);
    reconciler.reconcile(&initial, &mut build_ctx, &mut mount_ctx);

    let visits_before = reconciler.mount_walk_visits();

    let next_child = RawLifecycleView::new(2, mount_count.clone(), unmount_count.clone());
    let next = ForwardingParentView::new(true, next_child);
    reconciler.force_full_tree_reconcile();
    reconciler.reconcile(&next, &mut build_ctx, &mut mount_ctx);

    assert!(
        reconciler.mount_walk_visits() > visits_before,
        "a structural reconcile must run the backstop mount walk"
    );
    assert_eq!(
        mount_count.load(Ordering::SeqCst),
        1,
        "the freshly inserted child must be mounted by the structural frame's walk"
    );
}
