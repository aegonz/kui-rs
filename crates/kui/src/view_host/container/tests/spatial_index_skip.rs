//! Inner-skip of the spatial-index rebuild.
//!
//! Completed layout now leaves the prior R-tree lazily stale while refreshing
//! routing identity immediately. Exact live-tree queries cover the stale
//! window, and the next indexed positional operation materializes the spatial
//! frame. The inner cache gate remains valuable for explicit materialization:
//! if collected entries are byte-identical, it skips `bulk_load`.
//!
//! These tests pin both policies: a re-walk whose entries are byte-identical
//! must not call `bulk_load`; changed layout must route from live geometry
//! before the deferred index refresh; and the first real positional event must
//! materialize the changed tree. The
//! `spatial_index_bulk_rebuilds` counter (cfg-gated introspection)
//! distinguishes "we re-walked" (`spatial_index_rebuild_invocations`)
//! from "we actually re-loaded the trees".

use super::*;
use crate::component::RebuildOutcome;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Interactive leaf whose width is read from a shared atomic at layout
/// time, so a test can flip its bounds between layout passes. Fixed
/// 60 px tall, parked at window origin.
///
/// `rebuild` reports `ContentChanged` and marks the element's layout
/// dirty, so each driven rebuild re-measures the element at the current
/// atomic width *without* a structural mutation — the fixed-topology /
/// changed-bounds case the inner skip must distinguish from a true
/// no-op. (A plain `rebuild -> true` would map to `StructureChanged`
/// and bump `structural_version`, defeating the topology gate.)
#[derive(Clone)]
struct ResizableHitView {
    id: ElementId,
    width: Arc<AtomicU32>,
}

struct ResizableHitElement {
    id: ElementId,
    width: Arc<AtomicU32>,
    dirty: crate::component::DirtyFlags,
}

impl View for ResizableHitView {
    type Element = ResizableHitElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ResizableHitElement {
            id: self.id,
            width: self.width.clone(),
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
    ) -> RebuildOutcome {
        element.width = self.width.clone();
        // Force the lifecycle layout cache to re-measure on the next
        // layout pass (the cache bypasses when `needs_layout` is set).
        element.dirty.clear_all();
        element.dirty.mark_layout();
        RebuildOutcome::ContentChanged
    }
}

impl Element for ResizableHitElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(self.width.load(Ordering::Relaxed) as f32, 60.0)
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

    fn participates_in_hit_testing(&self) -> bool {
        true
    }
}

fn resizable_container(id: ElementId, width: Arc<AtomicU32>) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let view = ResizableHitView { id, width };
    let view_factory: ViewFactory = Box::new(move || Box::new(view.clone()));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    container
}

#[test]
fn skips_bulk_rebuild_when_interactive_bounds_unchanged() {
    let id = ElementId::new();
    let width = Arc::new(AtomicU32::new(100));
    let mut container = resizable_container(id, width);

    let after_mount_bulk = container.spatial_index_bulk_rebuilds();
    let after_mount_walks = container.spatial_index_rebuild_invocations();
    assert!(
        after_mount_bulk > 0,
        "initial mount must load the R-trees at least once (got {after_mount_bulk})"
    );

    // Simulate five layout-every-frame passes with stationary bounds:
    // force the outer cache gate to fall through (as `layout()` does
    // when it re-measures the tree) but leave the tree untouched, so the
    // re-walk produces byte-identical entries.
    for _ in 0..5 {
        container.layout_changed_since_last_index_rebuild = true;
        container.rebuild_spatial_index();
    }

    let walks = container.spatial_index_rebuild_invocations() - after_mount_walks;
    let bulk = container.spatial_index_bulk_rebuilds() - after_mount_bulk;
    assert_eq!(
        walks, 5,
        "all 5 forced rebuilds must fall through the outer gate and re-walk \
         (got {walks})"
    );
    assert_eq!(
        bulk, 0,
        "stationary interactive bounds must skip every `bulk_load`; the trees \
         already hold the correct entries (got {bulk} re-loads)"
    );

    // Hit-testing must still resolve through the (un-rebuilt) trees.
    let hit = container
        .hit_test_interactive(Point::new(50.0, 30.0))
        .expect("point inside the 100x60 element must hit after skip frames");
    assert_eq!(hit.id, id, "skip frame must not change the hit target");
}

#[test]
fn changed_layout_defers_bulk_rebuild_and_reroutes_from_live_geometry() {
    let id = ElementId::new();
    let width = Arc::new(AtomicU32::new(100));
    let mut container = resizable_container(id, Arc::clone(&width));

    let before_bulk = container.spatial_index_bulk_rebuilds();

    // A point 30 px past the original right edge currently misses.
    assert!(
        container
            .hit_test_interactive(Point::new(130.0, 30.0))
            .is_none(),
        "point at x=130 is outside the 100 px-wide element before the resize"
    );

    // Grow the element to 200 px wide and relayout. `rebuild` reports
    // ContentChanged + marks the element layout-dirty, so the element
    // re-measures at the new width with `structural_version` pinned —
    // the fixed-topology / changed-bounds branch the skip must NOT take.
    width.store(200, Ordering::Relaxed);
    mark_fixture_root_dirty(&mut container);
    container.rebuild();
    container.layout();

    let bulk = container.spatial_index_bulk_rebuilds() - before_bulk;
    assert_eq!(
        bulk, 0,
        "layout must leave the previous R-tree lazily stale until an indexed \
         positional query needs it"
    );
    assert!(container.layout_changed_since_last_index_rebuild);

    // The previously-missing point now lands inside the widened element.
    let hit = container
        .hit_test_interactive(Point::new(130.0, 30.0))
        .expect("point at x=130 must hit after the element grows to 200 px wide");
    assert_eq!(hit.id, id, "widened element must own the new hit region");

    // Real positional input materializes the deferred index before routing.
    container.handle_input(InputEvent::MouseMoved {
        x: 130.0,
        y: 30.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.spatial_index_bulk_rebuilds() > before_bulk,
        "the first positional event after layout must refresh the indexed frame"
    );
    assert!(!container.layout_changed_since_last_index_rebuild);
}

#[test]
fn hit_test_correct_after_skip_then_change() {
    let id = ElementId::new();
    let width = Arc::new(AtomicU32::new(120));
    let mut container = resizable_container(id, Arc::clone(&width));

    // Skip frame (stationary): hit resolves to the element.
    container.layout_changed_since_last_index_rebuild = true;
    container.rebuild_spatial_index();
    assert_eq!(
        container
            .hit_test_interactive(Point::new(60.0, 30.0))
            .map(|h| h.id),
        Some(id),
        "centre hit must resolve after a skip frame"
    );

    // Shrink so x=110 now misses, relayout, and confirm the stale-frame query
    // observes the tighter live bounds (fixed topology, changed geometry).
    width.store(80, Ordering::Relaxed);
    mark_fixture_root_dirty(&mut container);
    container.rebuild();
    container.layout();
    assert!(
        container
            .hit_test_interactive(Point::new(110.0, 30.0))
            .is_none(),
        "x=110 must miss after the element shrinks to 80 px wide"
    );
    assert_eq!(
        container
            .hit_test_interactive(Point::new(40.0, 30.0))
            .map(|h| h.id),
        Some(id),
        "x=40 must still hit the 80 px-wide element"
    );
}

/// Allocation guard: a skip-frame `rebuild_spatial_index` (layout ran but
/// interactive bounds are stationary) must allocate near-zero. Live
/// guard (audit E7): kui's lib-test binary installs the counting
/// allocator and the delta is thread-local, so this bites on every
/// `cargo test` run. The threshold is generous (≤2) to tolerate
/// incidental allocations outside the rebuild itself.
#[test]
fn skip_frame_rebuild_allocates_near_zero() {
    use crate::alloc_counter::AllocSnapshot;

    let id = ElementId::new();
    let width = Arc::new(AtomicU32::new(150));
    let mut container = resizable_container(id, width);

    // Warm up the reusable buffers and id maps with one forced skip
    // rebuild so capacities are settled before measuring.
    container.layout_changed_since_last_index_rebuild = true;
    container.rebuild_spatial_index();

    let before = AllocSnapshot::current_thread();
    for _ in 0..50 {
        container.layout_changed_since_last_index_rebuild = true;
        container.rebuild_spatial_index();
    }
    let delta = AllocSnapshot::current_thread().delta_since(before);

    assert!(
        delta.allocs <= 2,
        "50 stationary skip-frame rebuilds should allocate ~0 times; got {} \
         (skip must reuse entry buffers + path Arcs and elide bulk_load)",
        delta.allocs,
    );
}

// ----------------------------------------------------------------------
// Keyed sibling reorder is a topology change → must advance structural_version.
//
// A `.key(...)`'d sibling swap inside a stack is a pure reorder
// (changed=true, any_replaced=false). Before the fix the stacks mapped
// only `any_replaced` to `StructureChanged`, so the reorder reported
// `ContentChanged` and `structural_version` stayed pinned even though the
// element tree's sibling order — and therefore every moved element's path —
// changed. That pinned version is the bug: it leaves the topology-keyed
// hit-test / dirty-path caches believing the tree is unchanged. ForEach /
// `KeyedListElement` already escalate a reorder to `StructureChanged`; the
// three stacks did not (ADR-021 optimized them to the finer
// `ContentChanged`), so they were inconsistent.
//
// NOTE on the end-to-end symptom: in the *current* tree the user-visible
// consequence (a stale spatial-entry path routing synthesized
// PointerEntered/MouseLeft to the wrong element) is masked, because
// `finalize_rebuild` eagerly calls `refresh_id_to_path()` on *any*
// `tree_changed` rebuild — so the spatial walk clones fresh paths
// regardless of `structural_version`. The
// `structural_version` assertion below is therefore the load-bearing
// regression guard (it fails if the fix is reverted); the hit-routing
// assertions are end-to-end coverage that happens to stay green either way.
// ----------------------------------------------------------------------

/// Which stack the reorder regression runs against. The fix is identical
/// across VStack/HStack/ZStack (all three shared the `any_replaced`-only
/// `rebuild_outcome`); these two cover the geometrically-separable cases.
#[derive(Clone, Copy, Debug)]
enum StackAxis {
    Vertical,
    Horizontal,
}

/// Fixed-size interactive leaf for the reorder regression. Its geometry is
/// constant across rebuilds, so the *only* thing the test mutates is the
/// slot order of two keyed siblings — any hit-test breakage is therefore
/// attributable to a stale path, never a bounds shift. It reports no
/// content change on rebuild, so the reorder signal can only originate in
/// the keyed-tuple reconciler, not in the leaf.
struct FixedHitLeaf {
    id: ElementId,
}

struct FixedHitElement {
    id: ElementId,
    dirty: crate::component::DirtyFlags,
}

impl View for FixedHitLeaf {
    type Element = FixedHitElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        FixedHitElement {
            id: self.id,
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for FixedHitElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(100.0, 60.0)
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

    fn participates_in_hit_testing(&self) -> bool {
        true
    }
}

/// Hit-test at `point`, then resolve the *path* the hit carries back to an
/// element and assert it is the same element the hit reported. This is the
/// assertion the pre-existing skip tests never made: `hit.id` is read
/// straight off the R-tree entry and stays correct even when the entry's
/// path is stale, so only resolving the path catches the reorder bug.
fn assert_hit_path_resolves(
    container: &mut ViewContainer,
    point: Point,
    expected: ElementId,
    label: &str,
) {
    let (hit_id, path) = {
        let hit = container
            .hit_test_interactive(point)
            .unwrap_or_else(|| panic!("{label}: expected an interactive hit"));
        (hit.id, hit.path.into_owned())
    };
    assert_eq!(hit_id, expected, "{label}: hit id");
    let resolved = container
        .element_at_path_mut(&path)
        .map(|(element, _bounds)| crate::component::AnyElement::element_id(element));
    assert_eq!(
        resolved,
        Some(expected),
        "{label}: path {path:?} must resolve to the hit element, not the sibling now \
         sitting at its old child index",
    );
}

fn keyed_reorder_advances_structural_version(axis: StackAxis) {
    let (handle, tx) = test_runtime_and_channel();
    let id_a = ElementId::new();
    let id_b = ElementId::new();
    // `false` → slot order (a, b); `true` → (b, a). The key always travels
    // with its leaf (a↔id_a, b↔id_b); only the slot order flips, so the
    // swap is a pure keyed reorder: changed=true, any_replaced=false.
    let swapped = Observable::new(false);

    let factory_swapped = swapped.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let leaf = |id| FixedHitLeaf { id };
            DynView::new(match (axis, ctx.read(&factory_swapped)) {
                (StackAxis::Vertical, false) => {
                    Box::new(VStack::new((leaf(id_a).key("a"), leaf(id_b).key("b"))))
                        as Box<dyn AnyView>
                }
                (StackAxis::Vertical, true) => {
                    Box::new(VStack::new((leaf(id_b).key("b"), leaf(id_a).key("a"))))
                }
                (StackAxis::Horizontal, false) => {
                    Box::new(HStack::new((leaf(id_a).key("a"), leaf(id_b).key("b"))))
                }
                (StackAxis::Horizontal, true) => {
                    Box::new(HStack::new((leaf(id_b).key("b"), leaf(id_a).key("a"))))
                }
            })
        }))
    });

    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    container.layout_changed_since_last_index_rebuild = true;
    container.rebuild_spatial_index();

    // Baseline: the two leaves occupy distinct regions and each hit-tests to
    // itself with a path that resolves back to itself. This isolates the
    // reorder as the cause of any post-swap change.
    let bounds_a = container.bounds_for_id(id_a).expect("leaf a has bounds");
    let bounds_b = container.bounds_for_id(id_b).expect("leaf b has bounds");
    assert_ne!(
        bounds_a, bounds_b,
        "the two leaves must occupy distinct regions for unambiguous hit points",
    );
    assert_hit_path_resolves(&mut container, bounds_a.center(), id_a, "pre-reorder a");
    assert_hit_path_resolves(&mut container, bounds_b.center(), id_b, "pre-reorder b");

    // Reorder the two keyed siblings (stationary cursor, same key set).
    let structural_before = container.reconciler.structural_version();
    swapped.set(true);
    container.rebuild();
    let structural_after = container.reconciler.structural_version();

    // Load-bearing regression assertion: a keyed sibling reorder moves every
    // swapped element to a new child index, so `structural_version` MUST
    // advance. Before the fix the stacks reported `ContentChanged` and this
    // stayed pinned, silently telling the topology-keyed hit-test and
    // dirty-path caches that nothing moved.
    assert!(
        structural_after > structural_before,
        "{axis:?}: a keyed sibling reorder must advance structural_version \
         (before={structural_before}, after={structural_after}); a pinned version \
         leaves the topology-keyed hit-test / dirty-path caches believing the tree \
         is unchanged",
    );

    container.layout();
    container.layout_changed_since_last_index_rebuild = true;
    container.rebuild_spatial_index();

    // The leaves physically swapped regions — confirms a real reorder rather
    // than a no-op rebuild.
    let moved_a = container.bounds_for_id(id_a).expect("leaf a still present");
    let moved_b = container.bounds_for_id(id_b).expect("leaf b still present");
    assert_eq!(
        moved_a, bounds_b,
        "leaf a must now occupy leaf b's former region after the swap",
    );
    assert_eq!(
        moved_b, bounds_a,
        "leaf b must now occupy leaf a's former region after the swap",
    );

    // End-to-end coverage: hit where each leaf now lives and require the
    // hit's path to resolve to that same leaf. (See the module-level note —
    // this stays green even without the fix because `refresh_id_to_path`
    // refreshes paths on every tree change; the `structural_version`
    // assertion above is the real guard.)
    assert_hit_path_resolves(&mut container, moved_a.center(), id_a, "post-reorder a");
    assert_hit_path_resolves(&mut container, moved_b.center(), id_b, "post-reorder b");
}

/// VStack: a keyed sibling reorder must advance `structural_version`.
#[test]
fn vstack_keyed_reorder_advances_structural_version() {
    keyed_reorder_advances_structural_version(StackAxis::Vertical);
}

/// HStack: a keyed sibling reorder must advance `structural_version`.
#[test]
fn hstack_keyed_reorder_advances_structural_version() {
    keyed_reorder_advances_structural_version(StackAxis::Horizontal);
}

// ----------------------------------------------------------------------
// Geometry authority across a second reconcile-before-layout window.
//
// The first completed layout below intentionally leaves the spatial index
// lazily stale. A keyed reorder then installs a new live topology without
// running layout. At that point neither a live-tree geometry walk nor an
// index rebuilt from that tree is sound: the child identities are in their
// new slots while `cached_child_bounds()` still describes the displayed
// layout. Positional channels must miss safely until layout regardless of
// whether the old index happened to be current: its geometry is coherent, but
// its participation and ancestor-routing contracts may have changed during
// the same reconcile.
// ----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GeometryEpochProbeEvent {
    MousePress,
    PointerSignal,
    PanZoomStart,
}

type GeometryEpochLog = Arc<Mutex<Vec<(ElementId, GeometryEpochProbeEvent)>>>;
type GeometryEpochBoundsLog = Arc<Mutex<Vec<(ElementId, Rect)>>>;

#[derive(Clone)]
struct GeometryEpochProbeView {
    id: ElementId,
    log: GeometryEpochLog,
    bounds_log: GeometryEpochBoundsLog,
    enabled: bool,
    width: f32,
}

struct GeometryEpochProbeElement {
    id: ElementId,
    log: GeometryEpochLog,
    bounds_log: GeometryEpochBoundsLog,
    enabled: bool,
    width: f32,
    dirty: crate::component::DirtyFlags,
}

impl View for GeometryEpochProbeView {
    type Element = GeometryEpochProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        GeometryEpochProbeElement {
            id: self.id,
            log: Arc::clone(&self.log),
            bounds_log: Arc::clone(&self.bounds_log),
            enabled: self.enabled,
            width: self.width,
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
    ) -> RebuildOutcome {
        let changed = element.enabled != self.enabled || element.width != self.width;
        element.log = Arc::clone(&self.log);
        element.bounds_log = Arc::clone(&self.bounds_log);
        element.enabled = self.enabled;
        element.width = self.width;
        element.dirty.clear_rebuild();
        if changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        }
    }
}

impl Element for GeometryEpochProbeElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(self.width, 60.0)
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

    fn participates_in_hit_testing(&self) -> bool {
        self.enabled
    }

    fn participates_in_pointer_signals(&self) -> bool {
        self.enabled
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
}

impl EventHandler for GeometryEpochProbeElement {
    fn on_event(
        &mut self,
        event: &InputEvent,
        _ctx: &crate::component::EventContext,
        bounds: Rect,
    ) -> EventOutcome {
        if let InputEvent::MouseButton { pressed, .. } = event {
            self.bounds_log.lock().unwrap().push((self.id, bounds));
            if !*pressed {
                return EventOutcome::ignored();
            }
            self.log
                .lock()
                .unwrap()
                .push((self.id, GeometryEpochProbeEvent::MousePress));
            return EventOutcome::handled();
        }
        EventOutcome::ignored()
    }

    fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        self.log
            .lock()
            .unwrap()
            .push((self.id, GeometryEpochProbeEvent::PointerSignal));
        EventOutcome::handled()
    }

    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        if matches!(event, PointerGestureEvent::PanZoomStart { .. }) {
            self.log
                .lock()
                .unwrap()
                .push((self.id, GeometryEpochProbeEvent::PanZoomStart));
        }
        EventOutcome::handled()
    }
}

struct NoopExclusiveSession;

impl crate::interaction::SessionHandler for NoopExclusiveSession {
    fn on_move(&mut self, _ctx: &mut crate::interaction::SessionCtx<'_>) {}

    fn on_end(
        &mut self,
        _ctx: &mut crate::interaction::SessionCtx<'_>,
        _reason: crate::interaction::SessionEndReason,
    ) {
    }
}

struct HolderBoundsSession {
    observed_bounds: Arc<Mutex<Option<Rect>>>,
}

impl crate::interaction::SessionHandler for HolderBoundsSession {
    fn on_move(&mut self, _ctx: &mut crate::interaction::SessionCtx<'_>) {}

    fn on_end(
        &mut self,
        ctx: &mut crate::interaction::SessionCtx<'_>,
        _reason: crate::interaction::SessionEndReason,
    ) {
        if let Some((_probe, bounds)) = ctx.holder_mut::<GeometryEpochProbeElement>() {
            *self.observed_bounds.lock().unwrap() = Some(bounds);
        }
    }
}

struct AwaitingLayoutGeometryFixture {
    container: ViewContainer,
    id_a: ElementId,
    id_b: ElementId,
    displayed_bounds_a: Rect,
    displayed_bounds_b: Rect,
    log: GeometryEpochLog,
    bounds_log: GeometryEpochBoundsLog,
}

fn awaiting_layout_geometry_fixture(
    index_stale_before_reconcile: bool,
) -> AwaitingLayoutGeometryFixture {
    awaiting_layout_geometry_fixture_with_contract_change(index_stale_before_reconcile, false)
}

fn awaiting_layout_geometry_fixture_with_contract_change(
    index_stale_before_reconcile: bool,
    disable_a_during_reconcile: bool,
) -> AwaitingLayoutGeometryFixture {
    let (handle, tx) = test_runtime_and_channel();
    let id_a = ElementId::new();
    let id_b = ElementId::new();
    let swapped = Observable::new(false);
    let a_enabled = Observable::new(true);
    let log = Arc::new(Mutex::new(Vec::new()));
    let bounds_log = Arc::new(Mutex::new(Vec::new()));

    let factory_swapped = swapped.clone();
    let factory_a_enabled = a_enabled.clone();
    let factory_log = Arc::clone(&log);
    let factory_bounds_log = Arc::clone(&bounds_log);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let swapped = ctx.read(&factory_swapped);
            let a_enabled = ctx.read(&factory_a_enabled);
            let probe = |id| GeometryEpochProbeView {
                id,
                log: Arc::clone(&factory_log),
                bounds_log: Arc::clone(&factory_bounds_log),
                enabled: id != id_a || a_enabled,
                width: if id == id_a { 80.0 } else { 140.0 },
            };
            DynView::new(if swapped {
                Box::new(HStack::new((probe(id_b).key("b"), probe(id_a).key("a"))))
                    as Box<dyn AnyView>
            } else {
                Box::new(HStack::new((probe(id_a).key("a"), probe(id_b).key("b"))))
            })
        }))
    });

    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    let displayed_bounds_a = container
        .element_bounds(id_a)
        .expect("probe a has initial bounds");
    let displayed_bounds_b = container
        .element_bounds(id_b)
        .expect("probe b has initial bounds");
    assert_ne!(displayed_bounds_a, displayed_bounds_b);

    if index_stale_before_reconcile {
        // A second, completed layout makes the retained index lazily stale while
        // leaving the two probe rectangles unchanged and live-tree geometry valid.
        container.resize(Size::new(401.0, 400.0));
        container.layout();
        assert!(container.layout_changed_since_last_index_rebuild);
        assert!(!container.needs_layout());
        assert_eq!(container.element_bounds(id_a), Some(displayed_bounds_a));
        assert_eq!(container.element_bounds(id_b), Some(displayed_bounds_b));
    }

    // Install the opposite keyed topology but deliberately do not layout it.
    // The displayed geometry is still A-left / B-right; the live tree is now
    // B-first / A-second and still carries the old per-slot child rectangles.
    swapped.set(true);
    if disable_a_during_reconcile {
        a_enabled.set(false);
    }
    container.rebuild();
    assert!(container.needs_layout());
    assert_eq!(
        container.spatial_geometry_authority,
        SpatialGeometryAuthority::AwaitingLayout,
        "every topology change must reject positional geometry until layout",
    );
    assert_eq!(
        container.layout_changed_since_last_index_rebuild, index_stale_before_reconcile,
        "reconcile must not materialize a lazily stale index merely because topology might change",
    );

    AwaitingLayoutGeometryFixture {
        container,
        id_a,
        id_b,
        displayed_bounds_a,
        displayed_bounds_b,
        log,
        bounds_log,
    }
}

fn mouse_press_at(point: Point) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: point.x,
        y: point.y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

#[test]
fn awaiting_layout_with_stale_index_mouse_button_misses_safely() {
    let mut fixture = awaiting_layout_geometry_fixture(true);

    fixture
        .container
        .handle_input(mouse_press_at(fixture.displayed_bounds_a.center()));

    let log = fixture.log.lock().unwrap().clone();
    assert!(
        log.is_empty(),
        "while topology awaits layout, the press must miss rather than target A or B from mixed epochs; log={log:?}",
    );
}

#[test]
fn awaiting_layout_with_stale_index_pointer_signal_misses_safely() {
    let mut fixture = awaiting_layout_geometry_fixture(true);
    let point = fixture.displayed_bounds_a.center();

    fixture
        .container
        .handle_pointer_signal_input(PointerSignalEvent::Scroll {
            delta: crate::input::ScrollDelta::Pixels { x: 0.0, y: -12.0 },
            x: point.x,
            y: point.y,
            timestamp: EventTimestamp::now(),
        });

    assert!(
        fixture.log.lock().unwrap().is_empty(),
        "while topology awaits layout, the wheel sample must miss rather than target mixed geometry",
    );
}

#[test]
fn awaiting_layout_with_stale_index_mouse_move_hover_misses_safely() {
    let mut fixture = awaiting_layout_geometry_fixture(true);
    let point = fixture.displayed_bounds_a.center();

    fixture.container.handle_input(InputEvent::MouseMoved {
        x: point.x,
        y: point.y,
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(
        fixture.container.interaction_state().hovered(),
        None,
        "generic MouseMoved hover must miss when no coherent completed frame survived reconciliation",
    );
}

#[test]
fn awaiting_layout_with_stale_index_pan_zoom_start_misses_safely() {
    let mut fixture = awaiting_layout_geometry_fixture(true);
    let point = fixture.displayed_bounds_a.center();

    fixture
        .container
        .handle_pointer_gesture_input(PointerGestureEvent::PanZoomStart {
            x: point.x,
            y: point.y,
            timestamp: EventTimestamp::now(),
        });

    assert!(
        fixture.log.lock().unwrap().is_empty(),
        "PanZoomStart must miss when the previous index does not describe the completed layout",
    );
    assert_eq!(
        fixture
            .container
            .pointer_gesture_latch
            .as_ref()
            .map(|latch| latch.target_id),
        None,
        "a safe miss must not establish a stateful gesture latch",
    );
}

#[test]
fn awaiting_layout_exclusive_session_move_completes_layout_before_hover() {
    let mut fixture = awaiting_layout_geometry_fixture(true);
    let point = fixture.displayed_bounds_a.center();
    let session = crate::interaction::PointerSession::exclusive(
        crate::gesture::PointerId::mouse_button(MouseButton::Left),
        fixture.id_a,
        point,
        Box::new(NoopExclusiveSession),
    );
    assert!(
        fixture
            .container
            .interaction_state
            .start_session(session)
            .is_none()
    );

    fixture.container.handle_input(InputEvent::MouseMoved {
        x: point.x,
        y: point.y,
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(
        fixture.container.interaction_state().hovered(),
        Some(fixture.id_b),
        "after the pending layout, the old A position belongs coherently to reordered B",
    );
    assert_eq!(
        fixture.container.spatial_geometry_authority,
        SpatialGeometryAuthority::LiveTree,
        "identity-owned move routing must complete pending layout before exposing bounds",
    );
}

#[test]
fn awaiting_layout_exclusive_release_uses_post_layout_holder_bounds_without_index_walk() {
    let mut fixture = awaiting_layout_geometry_fixture(true);
    let point = fixture.displayed_bounds_b.center();
    let observed_bounds = Arc::new(Mutex::new(None));
    let session = crate::interaction::PointerSession::exclusive(
        crate::gesture::PointerId::mouse_button(MouseButton::Left),
        fixture.id_a,
        fixture.displayed_bounds_a.center(),
        Box::new(HolderBoundsSession {
            observed_bounds: Arc::clone(&observed_bounds),
        }),
    );
    assert!(
        fixture
            .container
            .interaction_state
            .start_session(session)
            .is_none()
    );
    let spatial_walks_before = fixture.container.spatial_index_rebuild_invocations();

    fixture.container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: point.x,
        y: point.y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert!(
        fixture
            .container
            .interaction_state
            .current_session()
            .is_none(),
        "the matching release must terminate the exclusive session",
    );
    assert_eq!(
        fixture.container.spatial_index_rebuild_invocations(),
        spatial_walks_before,
        "exclusive matching release may complete layout but must not materialize an R-tree it does not query",
    );
    assert!(
        fixture.log.lock().unwrap().is_empty(),
        "the terminal release must not leak to A, B, or the generic element tree",
    );
    assert_eq!(
        fixture.container.spatial_geometry_authority,
        SpatialGeometryAuthority::LiveTree,
        "terminal session routing must complete the pending layout before resolving holder bounds",
    );
    let expected_bounds = fixture
        .container
        .element_bounds(fixture.id_a)
        .expect("A has post-layout bounds");
    assert_ne!(
        expected_bounds, fixture.displayed_bounds_b,
        "unequal probe widths make the old B slot observably different from A's post-layout geometry",
    );
    assert_eq!(
        *observed_bounds.lock().unwrap(),
        Some(expected_bounds),
        "the session holder must receive A's completed-layout bounds, never the old B slot at A's new path",
    );
}

#[test]
fn awaiting_layout_captured_release_uses_post_layout_target_bounds() {
    let mut fixture = awaiting_layout_geometry_fixture(true);
    fixture
        .container
        .interaction_state
        .request_capture(fixture.id_a);

    fixture.container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: fixture.displayed_bounds_b.center().x,
        y: fixture.displayed_bounds_b.center().y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(
        fixture.container.interaction_state().captured(),
        None,
        "the terminal release must surrender capture",
    );
    assert_eq!(
        fixture.container.spatial_geometry_authority,
        SpatialGeometryAuthority::LiveTree,
        "captured positional routing must complete pending layout",
    );
    let expected_bounds = fixture
        .container
        .element_bounds(fixture.id_a)
        .expect("A has post-layout bounds");
    assert_ne!(expected_bounds, fixture.displayed_bounds_b);
    assert_eq!(
        fixture.bounds_log.lock().unwrap().as_slice(),
        &[(fixture.id_a, expected_bounds)],
        "capture must deliver to A with A's completed bounds, not the old B slot at A's new path",
    );
}

#[test]
fn awaiting_layout_with_stale_index_element_bounds_misses_safely() {
    let fixture = awaiting_layout_geometry_fixture(true);

    assert_eq!(
        fixture.container.element_bounds(fixture.id_a),
        None,
        "A must not expose a rectangle from a spatial frame older than the completed layout",
    );
    assert_eq!(
        fixture.container.element_bounds(fixture.id_b),
        None,
        "B must not expose mixed topology and stale geometry",
    );
}

#[test]
fn awaiting_layout_with_current_index_mouse_button_misses_safely() {
    let mut fixture = awaiting_layout_geometry_fixture(false);

    fixture
        .container
        .handle_input(mouse_press_at(fixture.displayed_bounds_a.center()));

    assert!(
        fixture.log.lock().unwrap().is_empty(),
        "even a current old index must not outlive reconcile-time participation and ancestor-routing changes",
    );
}

#[test]
fn reorder_and_hit_test_revocation_in_one_rebuild_misses_before_layout() {
    let mut fixture = awaiting_layout_geometry_fixture_with_contract_change(false, true);

    fixture
        .container
        .handle_input(mouse_press_at(fixture.displayed_bounds_a.center()));

    assert!(
        fixture.log.lock().unwrap().is_empty(),
        "a structural reconcile that also revokes A's hit-test contract must not dispatch through the old CLICK entry",
    );
}

#[test]
fn same_topology_contract_toggle_is_live_validated_before_layout() {
    let (handle, tx) = test_runtime_and_channel();
    let id = ElementId::new();
    let filler_id = ElementId::new();
    let enabled = Observable::new(true);
    let log = Arc::new(Mutex::new(Vec::new()));
    let bounds_log = Arc::new(Mutex::new(Vec::new()));
    let factory_enabled = enabled.clone();
    let factory_log = Arc::clone(&log);
    let factory_bounds_log = Arc::clone(&bounds_log);
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            HStack::new((
                GeometryEpochProbeView {
                    id,
                    log: Arc::clone(&factory_log),
                    bounds_log: Arc::clone(&factory_bounds_log),
                    enabled: ctx.read(&factory_enabled),
                    width: 100.0,
                }
                .key("probe"),
                FixedHitLeaf { id: filler_id }.key("filler"),
            ))
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    let point = container
        .element_bounds(id)
        .expect("enabled probe has bounds")
        .center();
    let structural_before = container.reconciler.structural_version();

    enabled.set(false);
    container.rebuild();
    assert_eq!(
        container.reconciler.structural_version(),
        structural_before,
        "changing only hit-test participation must remain content-only",
    );
    assert!(container.needs_layout());

    container.handle_input(mouse_press_at(point));

    assert!(
        log.lock().unwrap().is_empty(),
        "the old R-tree CLICK capability must not dispatch into the same-id element after it disables hit testing",
    );
}
