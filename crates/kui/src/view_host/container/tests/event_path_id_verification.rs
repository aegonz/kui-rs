//! Element-identity verification on cached event paths (audit G1 step 1).
//!
//! The hit-test caches (R-tree entries, `id_to_path`) key their validity
//! on `structural_version`, but containers reconcile children through the
//! bool-returning `reconcile_any`, which discards `StructureChanged`
//! outcomes from deep descendants. A child-list mutation two levels down
//! can therefore shift sibling indices while `structural_version` stays
//! pinned — and an event dispatched through a stale cached index path
//! resolves to whatever element NOW sits at those indices, delivering the
//! event to the wrong element.
//!
//! These tests pin the stopgap that makes wrong-target delivery
//! impossible regardless of when (or whether) the richer outcome
//! propagation lands:
//!
//! 1. The post-reconcile id-path census detects topology drift even when the
//!    custom container reports only `ContentChanged`; positional input then
//!    misses until layout establishes a coherent frame.
//! 2. `build_event_path` still verifies the resolved leaf's `element_id`
//!    against the id a remaining path cache expected, and re-resolves via a
//!    fresh tree walk on mismatch.
//! 3. `rebuild_spatial_index` indexes ids missing from `id_to_path` even
//!    on topology-unchanged frames, so elements materialized outside the
//!    reconciler's view (e.g. during layout) stay routable for
//!    capture/session lookups.

use super::*;
use crate::component::{ElementNode, EventContext, RebuildOutcome};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Interactive fixed-size leaf that records every target-phase delivery
/// (`on_event`) into a shared log. Capture/bubble phases are not
/// recorded, so each log entry is precisely "this element was the
/// dispatch TARGET".
struct RecordingLeafElement {
    id: ElementId,
    log: Arc<Mutex<Vec<ElementId>>>,
    dirty: crate::component::DirtyFlags,
    focusable: bool,
}

impl RecordingLeafElement {
    fn node(id: ElementId, log: &Arc<Mutex<Vec<ElementId>>>) -> ElementNode {
        ElementNode::new(Self {
            id,
            log: Arc::clone(log),
            dirty: crate::component::DirtyFlags::default(),
            focusable: false,
        })
    }

    fn focusable_node(id: ElementId, log: &Arc<Mutex<Vec<ElementId>>>) -> ElementNode {
        ElementNode::new(Self {
            id,
            log: Arc::clone(log),
            dirty: crate::component::DirtyFlags::default(),
            focusable: true,
        })
    }
}

impl Element for RecordingLeafElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(50.0, 60.0)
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

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn crate::component::EventHandler> {
        Some(self)
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        self.focusable.then_some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        if self.focusable { Some(self) } else { None }
    }
}

impl crate::component::EventHandler for RecordingLeafElement {
    fn on_event(
        &mut self,
        _event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        self.log.lock().expect("log lock").push(self.id);
        EventOutcome::handled()
    }
}

impl Focusable for RecordingLeafElement {
    fn focus_behavior(&self) -> FocusBehavior {
        FocusBehavior::focusable()
    }
}

/// Middle container: slots children horizontally at fixed 50 px
/// intervals BY INDEX. Removing the first child therefore shifts every
/// remaining sibling one slot left — indices and geometry both move.
struct MiddleElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: crate::component::DirtyFlags,
}

impl Element for MiddleElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.child_bounds.clear();
        for (i, child) in self.children.iter_mut().enumerate() {
            let size = ctx.layout_child(child, BoxConstraints::unbounded(), true);
            self.child_bounds.push(Rect::from_xywh(
                i as f32 * 50.0,
                0.0,
                size.width,
                size.height,
            ));
        }
        constraints.constrain(Size::new(self.children.len() as f32 * 50.0, 60.0))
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

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }
}

/// Root element: a single full-size middle child. The deep child list
/// the test mutates lives at depth 2 (`root.children[0].children[i]`).
struct DeepRootElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: crate::component::DirtyFlags,
}

impl Element for DeepRootElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = constraints.constrain(Size::new(400.0, 400.0));
        if let Some(middle) = self.children.first_mut() {
            // Lay the middle out directly (bypassing the owner's
            // id-keyed size cache) so a root relayout deterministically
            // re-runs the middle's `layout` — the lazy fixture
            // materializes children there.
            let _ = middle
                .as_element_mut()
                .layout(BoxConstraints::unbounded(), ctx);
        }
        self.child_bounds.clear();
        self.child_bounds.push(Rect::new(Point::ZERO, size));
        size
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

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }
}

/// Root view that mutates the DEEP child list (two levels down) during
/// rebuild while reporting only `ContentChanged` — modeling exactly what
/// containers do today when a descendant's structural outcome is
/// flattened to a bool through `reconcile_any` (audit G1). The
/// `structural_version` therefore stays pinned across a real topology
/// change.
#[derive(Clone)]
struct DeepListView {
    root_id: ElementId,
    middle_id: ElementId,
    leaf_ids: [ElementId; 3],
    drop_first: Arc<AtomicBool>,
    log: Arc<Mutex<Vec<ElementId>>>,
}

impl View for DeepListView {
    type Element = DeepRootElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        let leaves: Vec<ElementNode> = self
            .leaf_ids
            .iter()
            .map(|&id| RecordingLeafElement::node(id, &self.log))
            .collect();
        let middle = MiddleElement {
            id: self.middle_id,
            children: leaves,
            child_bounds: Vec::new(),
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        };
        DeepRootElement {
            id: self.root_id,
            children: vec![ElementNode::new(middle)],
            child_bounds: Vec::new(),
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
        if self.drop_first.load(Ordering::Relaxed) {
            let middle = element.children[0]
                .as_element_mut()
                .as_any_mut()
                .downcast_mut::<MiddleElement>()
                .expect("middle child is a MiddleElement");
            if middle.children.len() == self.leaf_ids.len() {
                // Remove the first deep sibling: every remaining leaf's
                // index shifts left by one. Deliberately reported as
                // ContentChanged — the lossy mapping under test.
                middle.children.remove(0);
            }
        }
        RebuildOutcome::ContentChanged
    }
}

fn deep_list_container(
    view: DeepListView,
) -> (ViewContainer, Arc<Mutex<Vec<ElementId>>>, Arc<AtomicBool>) {
    let (handle, tx) = test_runtime_and_channel();
    let log = Arc::clone(&view.log);
    let drop_first = Arc::clone(&view.drop_first);
    let view_factory: ViewFactory = Box::new(move || Box::new(view.clone()));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    (container, log, drop_first)
}

/// Press-only click: one positional event, one expected target-phase
/// delivery (a release would route a second event and double the log).
fn press_at(container: &mut ViewContainer, x: f32, y: f32) {
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x,
        y,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
}

/// THE wrong-target regression. Three leaves [a, b, c] sit in 50 px
/// slots under a middle container. A click on `b` lands on `b`. Then the
/// deep list drops `a` (indices shift: b→0, c→1) on a frame whose root
/// outcome is only ContentChanged — `structural_version` stays pinned —
/// and the next event arrives BEFORE the next layout pass (the
/// rebuild→layout window every real frame has). The stale R-tree entry
/// still maps b's old slot to index path [0, 1], which now resolves to
/// `c`: without leaf verification the event is DELIVERED TO `c`, an
/// element the user never clicked.
///
/// The contract: the event must never be delivered to a different element
/// than the one the old frame described. This content-reported topology drift
/// is detected by the id-path census and must miss until layout.
#[test]
fn stale_index_path_must_not_deliver_to_a_different_element() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let view = DeepListView {
        root_id: ElementId::new(),
        middle_id: ElementId::new(),
        leaf_ids: [ElementId::new(), ElementId::new(), ElementId::new()],
        drop_first: Arc::new(AtomicBool::new(false)),
        log: Arc::clone(&log),
    };
    let [id_a, id_b, id_c] = view.leaf_ids;
    let (mut container, log, drop_first) = deep_list_container(view);

    // Sanity: a click in b's slot (50..100) is delivered to b.
    press_at(&mut container, 75.0, 30.0);
    assert_eq!(
        log.lock().expect("log lock").as_slice(),
        &[id_b],
        "baseline: the click in b's slot must reach b"
    );
    log.lock().expect("log lock").clear();

    // Drop the FIRST deep sibling on a content-only frame. The root
    // outcome is ContentChanged, so structural_version must stay pinned
    // (this is the lossy container behavior the stopgap defends
    // against; step 2 of G1 fixes the propagation itself).
    let structural_before = container.reconciler.structural_version();
    drop_first.store(true, Ordering::Relaxed);
    mark_fixture_root_dirty(&mut container);
    container.rebuild();
    assert_eq!(
        container.reconciler.structural_version(),
        structural_before,
        "precondition: the deep list change must NOT bump structural_version \
         (a content-only root outcome) — otherwise this test is not \
         exercising the stale-path window"
    );
    assert_eq!(
        container.spatial_geometry_authority,
        SpatialGeometryAuthority::AwaitingLayout,
        "the id-path census must detect child topology drift even when the custom container reports only ContentChanged",
    );

    // The next event arrives before layout (the rebuild→layout window).
    // The R-tree still holds b at slot 50..100 with index path [0, 1] —
    // which now resolves to c.
    press_at(&mut container, 75.0, 30.0);

    let delivered = log.lock().expect("log lock").clone();
    assert!(
        !delivered.contains(&id_c),
        "an event hit-tested to b (id {id_b:?}) was DELIVERED to c \
         (id {id_c:?}) through a stale cached index path; delivered log: \
         {delivered:?}. The dispatcher must verify the resolved leaf's \
         identity and re-resolve (or miss) instead",
    );
    assert!(
        !delivered.contains(&id_a),
        "the removed leaf a must not receive events; delivered: {delivered:?}",
    );
}

/// Companion coverage for the safe-miss half of the contract. Even when the
/// old entry's element is still alive, a child-list mutation reported only as
/// ContentChanged leaves no trustworthy positional frame until layout.
#[test]
fn stale_index_path_misses_while_topology_awaits_layout() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let view = DeepListView {
        root_id: ElementId::new(),
        middle_id: ElementId::new(),
        leaf_ids: [ElementId::new(), ElementId::new(), ElementId::new()],
        drop_first: Arc::new(AtomicBool::new(false)),
        log: Arc::clone(&log),
    };
    let (mut container, log, drop_first) = deep_list_container(view);

    press_at(&mut container, 75.0, 30.0);
    log.lock().expect("log lock").clear();

    drop_first.store(true, Ordering::Relaxed);
    mark_fixture_root_dirty(&mut container);
    container.rebuild();

    press_at(&mut container, 75.0, 30.0);
    let delivered = log.lock().expect("log lock").clone();
    assert!(
        delivered.is_empty(),
        "a content-reported topology mutation must safely miss before layout; delivered: {delivered:?}",
    );
}

/// Lazily-materialized middle: starts with one leaf; when the flag is
/// set its LAYOUT pass appends a second leaf. The reconciler never sees
/// the addition (no rebuild outcome at all), so `structural_version`
/// stays pinned and the eager `refresh_id_to_path` (which runs on
/// rebuilds only) never indexes the new id. Models virtualized
/// containers that materialize children during layout.
struct LazyMiddleElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: crate::component::DirtyFlags,
    materialize_second: Arc<AtomicBool>,
    second_id: ElementId,
    log: Arc<Mutex<Vec<ElementId>>>,
}

impl Element for LazyMiddleElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if self.materialize_second.load(Ordering::Relaxed) && self.children.len() == 1 {
            self.children
                .push(RecordingLeafElement::node(self.second_id, &self.log));
        }
        self.child_bounds.clear();
        for (i, child) in self.children.iter_mut().enumerate() {
            let size = ctx.layout_child(child, BoxConstraints::unbounded(), true);
            self.child_bounds.push(Rect::from_xywh(
                i as f32 * 50.0,
                0.0,
                size.width,
                size.height,
            ));
        }
        constraints.constrain(Size::new(self.children.len() as f32 * 50.0, 60.0))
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

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }
}

#[derive(Clone)]
struct LazyListView {
    root_id: ElementId,
    middle_id: ElementId,
    first_id: ElementId,
    second_id: ElementId,
    materialize_second: Arc<AtomicBool>,
    log: Arc<Mutex<Vec<ElementId>>>,
}

impl View for LazyListView {
    type Element = DeepRootElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        let middle = LazyMiddleElement {
            id: self.middle_id,
            children: vec![RecordingLeafElement::node(self.first_id, &self.log)],
            child_bounds: Vec::new(),
            dirty: crate::component::DirtyFlags::needs_rebuild(),
            materialize_second: Arc::clone(&self.materialize_second),
            second_id: self.second_id,
            log: Arc::clone(&self.log),
        };
        DeepRootElement {
            id: self.root_id,
            children: vec![ElementNode::new(middle)],
            child_bounds: Vec::new(),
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
        // Mark the middle layout-dirty so the owner's layout cache
        // re-runs its `layout` (where materialization happens) instead
        // of returning the cached size.
        let middle = element.children[0]
            .as_element_mut()
            .as_any_mut()
            .downcast_mut::<LazyMiddleElement>()
            .expect("middle child is a LazyMiddleElement");
        middle.dirty.clear_all();
        middle.dirty.mark_layout();
        RebuildOutcome::ContentChanged
    }
}

/// Audit G1 step 1(b): an element materialized during LAYOUT on a
/// topology-unchanged frame must still land in `id_to_path` when the
/// spatial walk encounters it — capture and session-holder routing
/// resolve ids through that map, and a missing entry silently breaks
/// them for the new element.
#[test]
fn fresh_ids_materialized_in_layout_are_indexed_on_content_frames() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let view = LazyListView {
        root_id: ElementId::new(),
        middle_id: ElementId::new(),
        first_id: ElementId::new(),
        second_id: ElementId::new(),
        materialize_second: Arc::new(AtomicBool::new(false)),
        log,
    };
    let second_id = view.second_id;
    let materialize = Arc::clone(&view.materialize_second);

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || Box::new(view.clone()));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    assert!(
        container.path_for_id(second_id).is_none(),
        "precondition: the second leaf does not exist yet"
    );

    // Materialize the second leaf during a layout pass on a frame whose
    // structural_version is pinned (no structural outcome anywhere).
    let structural_before = container.reconciler.structural_version();
    materialize.store(true, Ordering::Relaxed);
    mark_fixture_root_dirty(&mut container);
    container.rebuild();
    container.layout();
    assert_eq!(
        container.reconciler.structural_version(),
        structural_before,
        "precondition: layout-time materialization must not bump \
         structural_version — otherwise this is not a topology-unchanged \
         walk"
    );

    let path = container.path_for_id(second_id);
    assert!(
        path.is_some(),
        "an element materialized during layout on a content frame must be \
         indexed in id_to_path by the spatial walk (capture/session routing \
         resolves ids through it); got None"
    );
    let path = path.expect("checked above").to_vec();
    let resolved = container
        .element_at_path_mut(&path)
        .map(|(element, _)| crate::component::AnyElement::element_id(element));
    assert_eq!(
        resolved,
        Some(second_id),
        "the indexed path must resolve to the materialized element"
    );
}

/// Virtualized containers can recycle their realized children from inside
/// `layout`, after rebuild bookkeeping has already refreshed `id_to_path`.
/// This fixture removes its first child during that window, shifting the
/// surviving child into the removed element's old slot without advancing the
/// reconciler's structural version.
struct LayoutRecyclingMiddleElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: crate::component::DirtyFlags,
    recycle_first: Arc<AtomicBool>,
}

impl Element for LayoutRecyclingMiddleElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if self.recycle_first.swap(false, Ordering::Relaxed) && self.children.len() > 1 {
            self.children.remove(0);
        }
        self.child_bounds.clear();
        for (i, child) in self.children.iter_mut().enumerate() {
            let size = ctx.layout_child(child, BoxConstraints::unbounded(), true);
            self.child_bounds.push(Rect::from_xywh(
                i as f32 * 50.0,
                0.0,
                size.width,
                size.height,
            ));
        }
        constraints.constrain(Size::new(self.children.len() as f32 * 50.0, 60.0))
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

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }
}

#[derive(Clone)]
struct LayoutRecyclingView {
    root_id: ElementId,
    middle_id: ElementId,
    first_id: ElementId,
    second_id: ElementId,
    recycle_first: Arc<AtomicBool>,
    log: Arc<Mutex<Vec<ElementId>>>,
}

impl View for LayoutRecyclingView {
    type Element = DeepRootElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        let middle = LayoutRecyclingMiddleElement {
            id: self.middle_id,
            children: vec![
                RecordingLeafElement::focusable_node(self.first_id, &self.log),
                RecordingLeafElement::focusable_node(self.second_id, &self.log),
            ],
            child_bounds: Vec::new(),
            dirty: crate::component::DirtyFlags::needs_rebuild(),
            recycle_first: Arc::clone(&self.recycle_first),
        };
        DeepRootElement {
            id: self.root_id,
            children: vec![ElementNode::new(middle)],
            child_bounds: Vec::new(),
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
        let middle = element.children[0]
            .as_element_mut()
            .as_any_mut()
            .downcast_mut::<LayoutRecyclingMiddleElement>()
            .expect("middle child is a LayoutRecyclingMiddleElement");
        middle.dirty.clear_all();
        middle.dirty.mark_layout();
        RebuildOutcome::ContentChanged
    }
}

type LayoutRecyclingRig = (
    ViewContainer,
    Arc<AtomicBool>,
    Arc<Mutex<Vec<ElementId>>>,
    ElementId,
    ElementId,
);

fn layout_recycling_container() -> LayoutRecyclingRig {
    let recycle_first = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(Vec::new()));
    let first_id = ElementId::new();
    let second_id = ElementId::new();
    let view = LayoutRecyclingView {
        root_id: ElementId::new(),
        middle_id: ElementId::new(),
        first_id,
        second_id,
        recycle_first: Arc::clone(&recycle_first),
        log: Arc::clone(&log),
    };
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || Box::new(view.clone()));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();
    (container, recycle_first, log, first_id, second_id)
}

fn recycle_first_during_layout(container: &mut ViewContainer, recycle_first: &AtomicBool) {
    let structural_before = container.reconciler.structural_version();
    recycle_first.store(true, Ordering::Relaxed);
    mark_fixture_root_dirty(container);
    container.rebuild();
    container.layout();
    assert_eq!(
        container.reconciler.structural_version(),
        structural_before,
        "precondition: layout-time recycling is invisible to structural_version",
    );
}

fn recycle_first_during_layout_only(container: &mut ViewContainer, recycle_first: &AtomicBool) {
    let structural_before = container.reconciler.structural_version();
    recycle_first.store(true, Ordering::Relaxed);
    container.resize(Size::new(401.0, 400.0));
    assert!(
        !container.needs_rebuild(),
        "precondition: this frame reaches layout without a rebuild that could invalidate focus",
    );
    container.layout();
    assert_eq!(
        container.reconciler.structural_version(),
        structural_before,
        "precondition: layout-time recycling is invisible to structural_version",
    );
}

#[test]
fn layout_time_recycling_prunes_removed_ids_and_reindexes_survivors() {
    let (mut container, recycle_first, _log, first_id, second_id) = layout_recycling_container();

    recycle_first_during_layout(&mut container, &recycle_first);

    assert!(
        container.path_for_id(first_id).is_none(),
        "the removed realized child must be pruned from id_to_path",
    );
    let second_path = container
        .path_for_id(second_id)
        .expect("the surviving child remains indexed")
        .to_vec();
    assert_eq!(
        container
            .element_at_path_mut(&second_path)
            .map(|(element, _)| element.element_id()),
        Some(second_id),
        "the surviving child must be indexed at its shifted live path",
    );
}

#[test]
fn layout_time_recycling_releases_capture_instead_of_retargeting_it() {
    let (mut container, recycle_first, log, first_id, second_id) = layout_recycling_container();
    container.interaction_state_mut().request_capture(first_id);

    recycle_first_during_layout(&mut container, &recycle_first);

    assert_eq!(
        container.interaction_state().captured(),
        None,
        "capture held by a recycled-away child must be released after layout",
    );
    log.lock().expect("log lock").clear();
    container.handle_input(InputEvent::MouseMoved {
        x: 300.0,
        y: 300.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(
        !log.lock().expect("log lock").contains(&second_id),
        "the survivor at the old slot must never receive the removed child's captured move",
    );
}

struct ResolvingSessionHandler {
    resolved_ids: Arc<Mutex<Vec<ElementId>>>,
}

impl crate::interaction::SessionHandler for ResolvingSessionHandler {
    fn on_move(&mut self, ctx: &mut crate::interaction::SessionCtx<'_>) {
        if let Some((leaf, _)) = ctx.holder_mut::<RecordingLeafElement>() {
            self.resolved_ids
                .lock()
                .expect("resolved-id log")
                .push(leaf.id);
        }
    }

    fn on_end(
        &mut self,
        _ctx: &mut crate::interaction::SessionCtx<'_>,
        _reason: crate::interaction::SessionEndReason,
    ) {
    }
}

#[test]
fn layout_time_recycling_never_resolves_session_holder_to_survivor() {
    let (mut container, recycle_first, _log, first_id, second_id) = layout_recycling_container();
    let resolved_ids = Arc::new(Mutex::new(Vec::new()));
    let session = crate::interaction::PointerSession::exclusive(
        crate::gesture::PointerId::mouse_button(crate::input::MouseButton::Left),
        first_id,
        Point::ZERO,
        Box::new(ResolvingSessionHandler {
            resolved_ids: Arc::clone(&resolved_ids),
        }),
    );
    container.interaction_state_mut().start_session(session);

    recycle_first_during_layout(&mut container, &recycle_first);
    let _ = container.route_session_move(300.0, 300.0);

    assert!(
        !resolved_ids
            .lock()
            .expect("resolved-id log")
            .contains(&second_id),
        "session holder lookup must miss a removed id, never downcast the survivor at its old path",
    );
}

#[test]
fn layout_time_recycling_re_resolves_the_focused_survivors_path() {
    let (mut container, recycle_first, _log, _first_id, second_id) = layout_recycling_container();
    press_at(&mut container, 75.0, 30.0);

    assert_eq!(
        container.interaction_state().focused(),
        Some(second_id),
        "precondition: the second realized child receives pointer focus",
    );
    let old_path = container
        .cached_focus_path
        .clone()
        .expect("focused child has a cached path");

    recycle_first_during_layout_only(&mut container, &recycle_first);

    let live_path = container
        .path_for_id(second_id)
        .expect("the focused survivor remains in the live id census")
        .to_vec();
    assert_ne!(
        live_path, old_path,
        "precondition: recycling shifts the focused survivor to a new path",
    );
    assert_eq!(
        container.cached_focus_path.as_deref(),
        Some(live_path.as_slice()),
        "post-layout focus refresh must re-resolve a surviving focused id at its new path",
    );
    assert_eq!(
        container
            .focus_manager()
            .focused()
            .map(|target| (target.element_id, target.path.as_slice(),)),
        Some((second_id, live_path.as_slice())),
        "FocusManager must publish the survivor's live id/path pair",
    );
}

#[test]
fn layout_time_recycling_never_keeps_focus_on_the_replacement_at_a_stale_path() {
    let (mut container, recycle_first, _log, first_id, second_id) = layout_recycling_container();
    press_at(&mut container, 25.0, 30.0);

    assert_eq!(
        container.interaction_state().focused(),
        Some(first_id),
        "precondition: the first realized child receives pointer focus",
    );

    recycle_first_during_layout_only(&mut container, &recycle_first);

    let live_path = container
        .path_for_id(second_id)
        .expect("the surviving sibling remains in the live id census")
        .to_vec();
    assert_eq!(
        container.interaction_state().focused(),
        Some(second_id),
        "the removed focused id must be replaced according to the existing sibling-restoration policy",
    );
    assert_eq!(
        container.cached_focus_path.as_deref(),
        Some(live_path.as_slice()),
        "the cached path must belong to the restored sibling, never the removed id",
    );
    assert_eq!(
        container
            .focus_manager()
            .focused()
            .map(|target| (target.element_id, target.path.as_slice(),)),
        Some((second_id, live_path.as_slice())),
        "FocusManager and InteractionState must agree on the restored live target",
    );
    assert_eq!(
        container
            .element_at_path_mut(&live_path)
            .map(|(element, _)| element.element_id()),
        Some(second_id),
        "the restored focus path must resolve to the focused element id",
    );
}
