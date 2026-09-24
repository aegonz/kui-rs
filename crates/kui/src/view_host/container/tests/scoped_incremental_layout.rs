//! Mounted regressions for scoped incremental-layout attribution and replay.

use super::*;
use crate::component::layout::{Padding, StylingScope, ZStack};
use crate::component::{
    BuildContext, Element, EventContext, EventHandler, EventOutcome, LayoutCtx, View,
};
use crate::environment::Environment;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size};
use crate::render::RenderContext;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScopeValue(i32);

#[derive(Clone)]
struct ScopedLayoutProbe {
    id: ElementId,
    reads: Arc<Mutex<Vec<i32>>>,
}

struct ScopedLayoutProbeElement {
    id: ElementId,
    reads: Arc<Mutex<Vec<i32>>>,
}

impl View for ScopedLayoutProbe {
    type Element = ScopedLayoutProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ScopedLayoutProbeElement {
            id: self.id,
            reads: Arc::clone(&self.reads),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.reads = Arc::clone(&self.reads);
        false
    }
}

impl Element for ScopedLayoutProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let value = ctx.get::<ScopeValue>().map_or(-1, |value| value.0);
        self.reads
            .lock()
            .expect("scope-read log mutex poisoned")
            .push(value);
        Element::compute_size(self, constraints)
    }

    // The probe must be a relayout boundary below the scope. Otherwise the
    // dirty walk reaches the root whether or not the scope's
    // `observes_descendant_layout` coordinator forces it up, and the fixtures
    // stop pinning that wiring. Its size depends only on its constraints.
    fn sized_by_parent(&self) -> bool {
        true
    }

    fn compute_size(&self, constraints: BoxConstraints) -> Size {
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl EventHandler for ScopedLayoutProbeElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if matches!(event, InputEvent::MouseMoved { .. }) {
            EventOutcome::layout().with_layout_target(self.id)
        } else {
            EventOutcome::ignored()
        }
    }
}

#[derive(Clone)]
struct CleanSiblingProbe {
    layouts: Arc<AtomicUsize>,
}

struct CleanSiblingProbeElement {
    id: ElementId,
    layouts: Arc<AtomicUsize>,
}

#[derive(Clone, Copy)]
struct RetargetingLayoutProbe {
    id: ElementId,
    requested_target: ElementId,
}

struct RetargetingLayoutProbeElement {
    id: ElementId,
    requested_target: ElementId,
    expanded: bool,
}

impl View for RetargetingLayoutProbe {
    type Element = RetargetingLayoutProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        RetargetingLayoutProbeElement {
            id: self.id,
            requested_target: self.requested_target,
            expanded: false,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.requested_target = self.requested_target;
        false
    }
}

impl Element for RetargetingLayoutProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let size = if self.expanded {
            Size::new(80.0, 30.0)
        } else {
            Size::new(20.0, 10.0)
        };
        constraints.constrain(size)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl EventHandler for RetargetingLayoutProbeElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        if matches!(event, InputEvent::MouseMoved { .. }) {
            self.expanded = true;
            EventOutcome::layout().with_layout_target(self.requested_target)
        } else {
            EventOutcome::ignored()
        }
    }
}

#[derive(Clone, Copy)]
struct LayoutTargetAnchor {
    id: ElementId,
}

struct LayoutTargetAnchorElement {
    id: ElementId,
}

impl View for LayoutTargetAnchor {
    type Element = LayoutTargetAnchorElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        LayoutTargetAnchorElement { id: self.id }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for LayoutTargetAnchorElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(1.0, 1.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl View for CleanSiblingProbe {
    type Element = CleanSiblingProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        CleanSiblingProbeElement {
            id: ElementId::new(),
            layouts: Arc::clone(&self.layouts),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.layouts = Arc::clone(&self.layouts);
        false
    }
}

impl Element for CleanSiblingProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.layouts.fetch_add(1, Ordering::Relaxed);
        constraints.constrain(Size::new(12.0, 12.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

#[test]
fn incremental_descendant_layout_reenters_environment_provider() {
    let probe_id = ElementId::new();
    let reads = Arc::new(Mutex::new(Vec::new()));
    let probe_reads = Arc::clone(&reads);
    let mut env = Environment::new();
    env.insert(ScopeValue(7));

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Padding::new(
            StylingScope::new(
                StylingScope::new(
                    ScopedLayoutProbe {
                        id: probe_id,
                        reads: Arc::clone(&probe_reads),
                    },
                    ScopeValue(42),
                ),
                ScopeValue(11),
            ),
            0.0,
        ))
    });
    let mut container = ViewContainer::with_environment(view_factory, env, handle, tx);
    container.resize(Size::new(120.0, 120.0));
    container.rebuild();
    container.layout();

    assert_eq!(
        *reads.lock().expect("scope-read log mutex poisoned"),
        vec![42],
        "initial layout must enter both nested scopes",
    );
    let full_before = container.full_relayout_passes();

    container.handle_input(InputEvent::MouseMoved {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.needs_layout(),
        "precondition: the probe must schedule an attributed relayout",
    );
    container.layout();

    assert_eq!(
        container.full_relayout_passes(),
        full_before,
        "the attributed event must stay on the incremental layout path",
    );
    assert_eq!(
        *reads.lock().expect("scope-read log mutex poisoned"),
        vec![42, 42],
        "incremental layout must re-enter the shallowest scoped coordinator",
    );
}

#[test]
fn incremental_scope_relayout_marks_the_path_through_a_clean_wrapper() {
    let probe_id = ElementId::new();
    let reads = Arc::new(Mutex::new(Vec::new()));
    let probe_reads = Arc::clone(&reads);
    let sibling_layouts = Arc::new(AtomicUsize::new(0));
    let probe_sibling_layouts = Arc::clone(&sibling_layouts);
    let mut env = Environment::new();
    env.insert(ScopeValue(7));

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Padding::new(
            StylingScope::new(
                ZStack::new((
                    Padding::new(
                        ScopedLayoutProbe {
                            id: probe_id,
                            reads: Arc::clone(&probe_reads),
                        },
                        0.0,
                    ),
                    CleanSiblingProbe {
                        layouts: Arc::clone(&probe_sibling_layouts),
                    },
                )),
                ScopeValue(42),
            ),
            0.0,
        ))
    });
    let mut container = ViewContainer::with_environment(view_factory, env, handle, tx);
    container.resize(Size::new(120.0, 120.0));
    container.rebuild();
    container.layout();

    assert_eq!(
        *reads.lock().expect("scope-read log mutex poisoned"),
        vec![42],
        "initial layout must enter the scope",
    );
    let sibling_before = sibling_layouts.load(Ordering::Relaxed);
    assert!(
        sibling_before > 0,
        "the sibling probe must lay out initially"
    );
    let full_before = container.full_relayout_passes();

    container.handle_input(InputEvent::MouseMoved {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.needs_layout(),
        "precondition: the leaf must schedule an attributed relayout",
    );
    container.layout();

    assert_eq!(
        container.full_relayout_passes(),
        full_before,
        "the attributed event must remain incremental",
    );
    assert_eq!(
        sibling_layouts.load(Ordering::Relaxed),
        sibling_before,
        "the clean sibling must remain a layout-owner cache hit",
    );
    assert_eq!(
        *reads.lock().expect("scope-read log mutex poisoned"),
        vec![42, 42],
        "the dirty path must be contiguous through the clean wrapper",
    );
}

#[test]
fn unknown_event_layout_target_falls_back_to_full_relayout() {
    let probe_id = ElementId::new();
    let unknown_target = ElementId::new();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(ZStack::new((RetargetingLayoutProbe {
            id: probe_id,
            requested_target: unknown_target,
        },)))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    assert_eq!(
        container
            .element_bounds(probe_id)
            .expect("mounted probe bounds")
            .size,
        Size::new(20.0, 10.0),
    );
    let full_before = container.full_relayout_passes();

    assert!(container.handle_input(InputEvent::MouseMoved {
        x: 5.0,
        y: 5.0,
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.needs_layout());

    container.layout();
    assert_eq!(
        container
            .element_bounds(probe_id)
            .expect("relayout probe bounds")
            .size,
        Size::new(80.0, 30.0),
        "an untrusted target must not leave the source element's old size cached",
    );
    assert_eq!(
        container.full_relayout_passes(),
        full_before + 1,
        "an unknown target must take the conservative full-layout path",
    );
}

#[test]
fn unrelated_event_layout_target_falls_back_to_full_relayout() {
    let probe_id = ElementId::new();
    let sibling_id = ElementId::new();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(ZStack::new((
            RetargetingLayoutProbe {
                id: probe_id,
                requested_target: sibling_id,
            },
            LayoutTargetAnchor { id: sibling_id },
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    assert_eq!(
        container
            .element_bounds(probe_id)
            .expect("mounted probe bounds")
            .size,
        Size::new(20.0, 10.0),
    );
    assert!(container.layout_owner.layout_root(sibling_id).is_some());
    let full_before = container.full_relayout_passes();

    assert!(container.handle_input(InputEvent::MouseMoved {
        x: 5.0,
        y: 5.0,
        timestamp: EventTimestamp::now(),
    }));
    container.layout();

    assert_eq!(
        container
            .element_bounds(probe_id)
            .expect("relayout probe bounds")
            .size,
        Size::new(80.0, 30.0),
        "an unrelated live target must not leave the source element's old size cached",
    );
    assert_eq!(
        container.full_relayout_passes(),
        full_before + 1,
        "a target outside the source's ancestor chain must use full layout",
    );
}

fn mounted_layout_scope_fixture() -> (ViewContainer, ElementId, ElementId) {
    let child_id = ElementId::new();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory =
        Box::new(move || Box::new(ZStack::new((LayoutTargetAnchor { id: child_id },))));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();
    let root_id = container
        .reconciler
        .root()
        .expect("mounted root")
        .element_id();
    assert!(container.layout_owner.layout_root(root_id).is_some());
    assert!(container.layout_owner.layout_root(child_id).is_some());
    (container, root_id, child_id)
}

#[test]
fn descendant_event_layout_target_falls_back_to_full_relayout() {
    let (mut container, source_ancestor, descendant_target) = mounted_layout_scope_fixture();
    let full_before = container.full_relayout_passes();

    let outcome = EventOutcome::layout()
        .with_layout_target(descendant_target)
        .with_layout_source(source_ancestor);
    container.apply_event_result(&outcome);
    container.layout();

    assert_eq!(
        container.full_relayout_passes(),
        full_before + 1,
        "a source cannot authorize a descendant as its incremental relayout owner",
    );
}

#[test]
fn stale_layout_source_path_falls_back_to_full_relayout() {
    let (mut container, ancestor_target, source_child) = mounted_layout_scope_fixture();
    let stale_path = container.id_to_path[&ancestor_target].clone();
    container.id_to_path.insert(source_child, stale_path);
    let full_before = container.full_relayout_passes();

    let outcome = EventOutcome::layout()
        .with_layout_target(ancestor_target)
        .with_layout_source(source_child);
    container.apply_event_result(&outcome);
    container.layout();

    assert_eq!(
        container.full_relayout_passes(),
        full_before + 1,
        "a cached path that resolves to a different live id must never authorize attribution",
    );
}

#[test]
fn unattributed_event_layout_falls_back_to_full_relayout() {
    let (mut container, _root, _child) = mounted_layout_scope_fixture();
    let full_before = container.full_relayout_passes();

    container.apply_event_result(&EventOutcome::layout());
    container.layout();

    assert_eq!(
        container.full_relayout_passes(),
        full_before + 1,
        "custom layout invalidation without host provenance must stay conservative",
    );
}
