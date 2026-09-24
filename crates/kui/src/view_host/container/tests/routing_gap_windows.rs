//! Id-routing gaps after overlay/structural rebuilds, and the one
//! aborting consumer of a permissive cache (audit G4).
//!
//! Three related findings:
//!
//! (a) `finalize_rebuild`'s `overlay_changed && !tree_changed` branch
//!     skipped `refresh_id_to_path` / `release_capture_if_missing` —
//!     elements freshly mounted into an overlay subtree on a tree-clean
//!     frame were unroutable by id until the next layout, and capture
//!     on elements the overlay change removed survived as a dead latch.
//!
//! (b) `collect_id_to_path` stopped at `is_semantic_boundary()` —
//!     elements INSIDE a boundary control (Button, Switch, Slider…)
//!     were invisible to `path_for_id`, so capture held by an inner id
//!     was incorrectly dropped by `release_capture_if_missing` on the
//!     next refresh. Boundaries hide descendants from semantic
//!     traversals (hit testing, focus, accessibility) — they do not
//!     revoke routing identity. (At audit time the post-layout spatial
//!     walk was believed to index boundary innards; at HEAD it stopped
//!     at boundaries too, so the gap was not a window — it was total.)
//!
//! (c) `dispatch_command_to_path` `.expect`ed its path to resolve — the
//!     ONE aborting consumer of a cache every sibling treats
//!     permissively. The accessibility `Action::Click` handler feeds it
//!     `cached_focus_path`, so an OS accessibility action arriving in
//!     window (a)/(b) panicked the app instead of missing.

use super::*;
use crate::component::ElementNode;
use crate::input::{Command, CommandScope};

/// Leaf with a caller-chosen id so tests can address it through the
/// id-routing maps.
#[derive(Clone)]
struct FixedIdProbeView {
    id: ElementId,
}

struct FixedIdProbeElement {
    id: ElementId,
    dirty: crate::component::DirtyFlags,
}

impl View for FixedIdProbeView {
    type Element = FixedIdProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        FixedIdProbeElement {
            id: self.id,
            dirty: crate::component::DirtyFlags::default(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.id != self.id;
        element.id = self.id;
        changed
    }
}

impl Element for FixedIdProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(40.0, 40.0))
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

// ====================================================================
// (a) overlay-changed-only rebuilds must refresh id routing
// ====================================================================

/// Modal content that mounts a probe leaf when the (non-reactive) flag
/// is set. Flipping the flag changes the OVERLAY subtree on a frame
/// whose main tree is clean: `rebuild()` runs `run_overlay_sync` (which
/// reconciles overlay content unconditionally) but not `run_reconcile`,
/// producing exactly the `overlay_changed && !tree_changed` window.
fn modal_probe_factory(show_inner: Arc<AtomicBool>, probe_id: ElementId) -> ViewFactory {
    Box::new(move || {
        let show_inner = Arc::clone(&show_inner);
        Box::new(Empty.with_modal(true, move || {
            let children: Vec<Box<dyn AnyView>> = if show_inner.load(Ordering::SeqCst) {
                vec![Box::new(FixedIdProbeView { id: probe_id })]
            } else {
                Vec::new()
            };
            VStack::new(children)
        }))
    })
}

/// (a): an element mounted into overlay content on an overlay-only
/// frame must be routable by id IMMEDIATELY after the rebuild — the
/// capture / session / accessibility channels resolve through
/// `path_for_id` in the rebuild→layout window every real frame has.
#[test]
fn overlay_only_rebuild_indexes_freshly_mounted_overlay_elements() {
    let show_inner = Arc::new(AtomicBool::new(false));
    let probe_id = ElementId::new();
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(
        modal_probe_factory(Arc::clone(&show_inner), probe_id),
        handle,
        tx,
    );
    container.resize(Size::new(400.0, 300.0));
    container.rebuild();
    container.layout();
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "precondition: the modal is shown"
    );
    assert!(
        container.path_for_id(probe_id).is_none(),
        "precondition: the probe is not mounted yet"
    );

    // Mount the probe inside the modal on a TREE-CLEAN frame: no dirty
    // marks, no observable writes — only the overlay content reconcile
    // changes. This is the overlay_changed && !tree_changed branch.
    show_inner.store(true, Ordering::SeqCst);
    container.rebuild();

    let path = container.path_for_id(probe_id).map(ToOwned::to_owned);
    assert!(
        path.is_some(),
        "an element freshly mounted into overlay content must be routable \
         by id immediately after the rebuild, before the next layout — \
         the overlay-changed branch must refresh id_to_path"
    );
    let resolved = container
        .element_at_path_mut(&path.expect("checked above"))
        .map(|(element, _)| element.element_id());
    assert_eq!(
        resolved,
        Some(probe_id),
        "the indexed path must resolve to the probe element"
    );
}

/// (a) second half: capture held by an element the overlay change
/// REMOVED must be released on the same frame — `release_capture_if_missing`
/// must run on the overlay-changed branch too, or events keep routing
/// into a dead latch until the next structural rebuild.
#[test]
fn overlay_only_rebuild_releases_capture_on_removed_overlay_elements() {
    let show_inner = Arc::new(AtomicBool::new(true));
    let probe_id = ElementId::new();
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(
        modal_probe_factory(Arc::clone(&show_inner), probe_id),
        handle,
        tx,
    );
    container.resize(Size::new(400.0, 300.0));
    container.rebuild();
    container.layout();
    assert!(
        container.path_for_id(probe_id).is_some(),
        "precondition: the probe inside the modal is indexed after layout"
    );

    // Capture the probe (drag handles inside overlays do this), then
    // remove it from the overlay content on a tree-clean frame.
    container.interaction_state.request_capture(probe_id);
    assert_eq!(container.interaction_state.captured(), Some(probe_id));

    show_inner.store(false, Ordering::SeqCst);
    container.rebuild();

    assert!(
        container.interaction_state.captured().is_none(),
        "capture held by an element the overlay change removed must be \
         released by the overlay-changed branch (release_capture_if_missing)"
    );
}

// ====================================================================
// (b) semantic boundaries must not revoke routing identity
// ====================================================================

/// Boundary control: hides its child from semantic traversals exactly
/// like Button / Switch / Slider do, while the child remains a live,
/// stateful element (visual content with its own element identity).
struct BoundaryControlElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: crate::component::DirtyFlags,
}

impl Element for BoundaryControlElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.child_bounds.clear();
        for child in &mut self.children {
            let size = ctx.layout_child(child, BoxConstraints::unbounded(), true);
            self.child_bounds.push(Rect::new(Point::ZERO, size));
        }
        constraints.constrain(Size::new(80.0, 40.0))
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

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_accessible(&self) -> Option<&dyn crate::component::Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn crate::component::Accessible> {
        Some(self)
    }
}

impl crate::component::Accessible for BoundaryControlElement {
    fn is_semantic_boundary(&self) -> bool {
        true
    }
}

#[derive(Clone)]
struct BoundaryControlView {
    id: ElementId,
    inner_id: ElementId,
}

impl View for BoundaryControlView {
    type Element = BoundaryControlElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        BoundaryControlElement {
            id: self.id,
            children: vec![ElementNode::new(FixedIdProbeElement {
                id: self.inner_id,
                dirty: crate::component::DirtyFlags::default(),
            })],
            child_bounds: Vec::new(),
            dirty: crate::component::DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        // Content-level change every rebuild: keeps the test's refresh
        // frames on the tree_changed path without structural noise.
        true
    }
}

fn boundary_container(inner_id: ElementId) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let view = BoundaryControlView {
        id: ElementId::new(),
        inner_id,
    };
    let view_factory: ViewFactory = Box::new(move || Box::new(view.clone()));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 100.0));
    container.rebuild();
    container.layout();
    container
}

/// (b): an element INSIDE a semantic boundary must be routable by id.
/// Boundaries limit hit-test / focus / accessibility recursion, not
/// routing identity — `id_to_path`'s own contract is "every id lands
/// in the index".
#[test]
fn elements_inside_semantic_boundaries_are_routable_by_id() {
    let inner_id = ElementId::new();
    let mut container = boundary_container(inner_id);

    let path = container.path_for_id(inner_id).map(ToOwned::to_owned);
    assert!(
        path.is_some(),
        "an element inside a semantic boundary must be in id_to_path — \
         the boundary hides it from hit testing, not from id routing"
    );
    let resolved = container
        .element_at_path_mut(&path.expect("checked above"))
        .map(|(element, _)| element.element_id());
    assert_eq!(resolved, Some(inner_id));
}

/// (b) capture half: capture held by an inside-boundary element must
/// survive the rebuild→layout window. The eager post-rebuild
/// `refresh_id_to_path` + `release_capture_if_missing` pair must see
/// the inner id, or the capture is dropped mid-gesture.
#[test]
fn capture_inside_semantic_boundary_survives_the_rebuild_window() {
    let inner_id = ElementId::new();
    let mut container = boundary_container(inner_id);

    container.interaction_state.request_capture(inner_id);
    assert_eq!(container.interaction_state.captured(), Some(inner_id));

    // A content-only rebuild WITHOUT a layout pass — the window every
    // real frame has between reconcile and layout.
    mark_fixture_root_dirty(&mut container);
    container.rebuild();

    assert_eq!(
        container.interaction_state.captured(),
        Some(inner_id),
        "capture held by an element inside a semantic boundary must \
         survive the rebuild window — release_capture_if_missing dropped \
         it because refresh_id_to_path skipped boundary descendants"
    );
    assert!(
        container.path_for_id(inner_id).is_some(),
        "the inner id must remain routable inside the window"
    );
}

// ====================================================================
// (c) stale command paths must miss, never panic
// ====================================================================

/// (c): `dispatch_command_to_path` is fed `cached_focus_path` by the
/// accessibility `Action::Click` handler. In window (a)/(b) that path
/// can be stale; the dispatch must be permissive like every sibling
/// consumer (ignored), not `.expect` the path into an abort.
#[test]
fn command_to_a_stale_path_is_ignored_not_a_panic() {
    let inner_id = ElementId::new();
    let mut container = boundary_container(inner_id);

    // A path that no longer (never) resolves — the shape a stale
    // cached_focus_path takes after the tree shrank under it.
    let stale_path = vec![0, 97, 3];
    let outcome = container.dispatch_command_to_path(
        &stale_path,
        Command::activate(),
        CommandScope::Focused,
        None,
    );

    assert!(
        outcome.is_ignored(),
        "a command dispatched to a stale path must be ignored — an OS \
         accessibility action in the rebuild window must never abort the app"
    );
}
