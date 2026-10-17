//! Audit G8: fixed O(tree) walks must not run on content / paint-only
//! frames.
//!
//! Three walk families are pinned here via cfg-gated invocation counters:
//!
//! - the declarative overlay-request collection
//!   (`collect_overlay_requests_recursive`), which ran on EVERY
//!   `rebuild()` call including the paint-only branch;
//! - the incremental-relayout boundary resolution, which resolved every
//!   dirty boundary via a full-tree DFS (`find_element_mut`) despite
//!   `id_to_path` having just been refreshed;
//! - the post-layout focus scans (`apply_pending_auto_focus` +
//!   `apply_pending_focus_requests`), which walked the whole tree every
//!   layout pass even when nothing could possibly be pending.
//!
//! Section (d) pins the census CONTRACT those gated focus scans rest
//! on: downstream `Focusable` implementors arming requests/auto-focus
//! from plain element fields must notify the censuses
//! (`kui::state::notify_focus_request_armed` /
//! `notify_auto_focus_armed`) — notified arms apply on the very next
//! layout body, and unnotified arms trip the debug-checked census at
//! the gate instead of being silently skipped forever.

use super::*;
use crate::component::RebuildOutcome;
use std::sync::atomic::AtomicU32;

// ---------------------------------------------------------------------
// (a) overlay-request collection on paint-only frames
// ---------------------------------------------------------------------

#[test]
fn paint_only_frame_skips_the_overlay_request_walk() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 100.0));
    container.rebuild();
    container.layout();

    let walks_before = container.overlay_collect_walk_invocations();

    // Three paint-only frames: a render-only mark (e.g. an opacity pulse
    // or a DirtyKind::Paint observable) repaints from the retained
    // primitive cache without a recompose. Overlay requests are element
    // state and element state only mutates during recompose, so the
    // full-tree request collection has nothing to discover here.
    let registry = container.dirty_registry();
    for _ in 0..3 {
        registry.mark_dirty_with_kind(ElementId::new(), crate::component::DirtyKind::Paint);
        let rebuilt = container.rebuild();
        assert!(!rebuilt, "a paint-only mark must not force a recompose");
    }

    let walks = container.overlay_collect_walk_invocations() - walks_before;
    assert_eq!(
        walks, 0,
        "3 paint-only frames ran {walks} overlay-request collection walks; \
         expected 0 (audit G8a)"
    );
}

// ---------------------------------------------------------------------
// (b) boundary resolution during incremental relayout
// ---------------------------------------------------------------------

/// Leaf whose width is read from a shared atomic at layout time and whose
/// rebuild reports a precise `ContentChanged` + layout-dirty mark — the
/// incremental-relayout shape (structural_version pinned, one boundary
/// enqueued). Mirrors `spatial_index_skip::ResizableHitView`.
#[derive(Clone)]
struct ResizableLeafView {
    id: ElementId,
    width: Arc<AtomicU32>,
}

struct ResizableLeafElement {
    id: ElementId,
    width: Arc<AtomicU32>,
    dirty: crate::component::DirtyFlags,
}

impl View for ResizableLeafView {
    type Element = ResizableLeafElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ResizableLeafElement {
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
        element.dirty.clear_all();
        element.dirty.mark_layout();
        RebuildOutcome::ContentChanged
    }
}

impl Element for ResizableLeafElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(self.width.load(Ordering::Relaxed) as f32, 40.0)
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

#[test]
fn incremental_relayout_resolves_boundaries_without_full_tree_dfs() {
    let id = ElementId::new();
    let width = Arc::new(AtomicU32::new(100));
    let view_width = Arc::clone(&width);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(VStack::new((
            ResizableLeafView {
                id,
                width: Arc::clone(&view_width),
            },
            TextView::new("static sibling").frame_size(160.0, 30.0),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 300.0));
    container.rebuild();
    container.layout();
    let bounds_before = container
        .element_bounds(id)
        .expect("leaf must have bounds after mount");

    let dfs_before = container.boundary_dfs_fallback_invocations();

    // Content tick: the leaf grows; its reconcile reports ContentChanged
    // and marks layout-dirty, so the layout pass takes the INCREMENTAL
    // branch and re-lays exactly one boundary. `finalize_rebuild` has
    // just refreshed `id_to_path` for this tree, so the boundary must
    // resolve through the index in O(depth) — not a full-tree DFS.
    width.store(220, Ordering::Relaxed);
    mark_fixture_root_dirty(&mut container);
    container.rebuild();
    container.layout();

    let bounds_after = container
        .element_bounds(id)
        .expect("leaf must still have bounds");
    assert_ne!(
        bounds_before.size.width, bounds_after.size.width,
        "precondition: the incremental relayout must actually re-measure the leaf"
    );
    assert!(
        (bounds_after.size.width - 220.0).abs() < 0.5,
        "the re-laid leaf must reflect the new width (got {})",
        bounds_after.size.width,
    );

    let dfs = container.boundary_dfs_fallback_invocations() - dfs_before;
    assert_eq!(
        dfs, 0,
        "the incremental drain resolved {dfs} boundaries via the full-tree \
         DFS; expected 0 — `id_to_path` was refreshed this frame and must \
         serve the lookup in O(depth) (audit G8b)"
    );
}

// ---------------------------------------------------------------------
// (c) post-layout focus scans on content frames
// ---------------------------------------------------------------------

#[test]
fn content_frame_with_no_focus_activity_skips_focus_walks() {
    let obs = Observable::new("alpha".to_string());
    let factory_obs = obs.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.read(&factory_obs);
                Box::new(VStack::new((
                    TextView::new(format!("Value {value}")).frame_size(160.0, 30.0),
                    Button::text("ok"),
                )))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 300.0));

    // The arm/request censuses are PROCESS-GLOBAL (arm sites must work
    // without a build-context registry), so concurrently running tests
    // can legitimately bump them and trip this container's gates.
    // Snapshot both censuses BEFORE the warm-up layout: every census
    // read a counted gate check compares against — the warm-up claim
    // included — then falls inside the [before, after] window, so the
    // end-to-end deltas bound the bumps any counted check can observe.
    let auto_before = crate::component::interactive::auto_focus_arm_generation();
    let req_before = crate::state::focus_request_generation();

    container.rebuild();
    container.layout();

    let walks_before = container.layout_focus_walk_invocations();

    // Three content recomposes: text changes only; no element was added
    // or removed, no auto-focus can have been armed, and no programmatic
    // focus request was issued — the focus scans have provably nothing
    // to find.
    for value in ["beta", "gamma", "delta"] {
        obs.set(value.to_string());
        container.rebuild();
        container.layout();
    }

    let walks = container.layout_focus_walk_invocations() - walks_before;
    let auto_delta = crate::component::interactive::auto_focus_arm_generation() - auto_before;
    let req_delta = crate::state::focus_request_generation() - req_before;

    // Gate mechanics (`container.rs` layout body): a counted walk fires
    // only when the census moved between the previous gate check's claim
    // (the warm-up layout's claim, for frame 1) and this frame's check —
    // at least one bump per counted walk, in per-frame windows that are
    // disjoint and all enclosed by [before, after]. Each census fires at
    // most once per layout-body frame and the counted window spans
    // exactly the loop's three frames, hence `min(3, delta)` per census.
    // Bumps landing outside the gate-check windows (between the snapshot
    // and the warm-up claim, or after the last gate check) inflate the
    // deltas without producing a counted walk, so the budget errs only
    // toward over-counting — never under. In a quiet process both deltas
    // are 0 and the assertion is exact.
    let walk_budget = auto_delta.min(3) + req_delta.min(3);
    assert!(
        walks <= walk_budget,
        "3 content-only frames ran {walks} layout-initiated focus walks; \
         expected at most {walk_budget} (0 unless concurrent tests bumped \
         the process-global focus censuses) (audit G8c)"
    );
}

/// Counterpart: Tab traversal must still work — the chain is collected
/// lazily at the keypress instead of eagerly per frame, and must reflect
/// trees that changed since the last layout-time collection ever ran.
#[test]
fn tab_traversal_navigates_with_lazily_collected_chain() {
    let obs = Observable::new("alpha".to_string());
    let factory_obs = obs.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.read(&factory_obs);
                Box::new(VStack::new((
                    TextView::new(format!("Value {value}")).frame_size(160.0, 30.0),
                    Button::text("first"),
                    Button::text("second"),
                )))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 300.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // A couple of content frames between mount and the first Tab.
    obs.set("beta".to_string());
    container.rebuild();
    container.layout();

    let tab = InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::Tab),
            physical_key: PhysicalKey::Code(PhysicalKeyCode::Tab),
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    };
    container.handle_input_outcome(tab.clone());
    let first = container
        .focused_element()
        .expect("first Tab must focus the first button via the lazily collected chain");

    container.handle_input_outcome(tab);
    let second = container
        .focused_element()
        .expect("second Tab must move focus to the second button");
    assert_ne!(
        first.element_id, second.element_id,
        "Tab must advance to the NEXT focusable in the freshly collected chain"
    );
}

/// Counterpart: a programmatic `FocusState::request_focus` issued on an
/// otherwise-quiet tree must still be applied by the next produced
/// rebuild — focus does not depend on unrelated future layout work.
#[test]
fn focus_request_still_applies_after_quiet_frames() {
    use crate::state::FocusState;

    let focus = FocusState::new();
    let field_focus = focus.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(
                    TextField::new(value)
                        .focus_state(field_focus.clone())
                        .frame_size(160.0, 34.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 100.0));
    container.rebuild();
    container.layout();

    // A few quiet produced frames so the focus-scan staleness from the
    // mount frame is fully consumed.
    for _ in 0..2 {
        container.rebuild();
        container.layout();
    }
    assert!(
        container.focused_element().is_none(),
        "precondition: nothing focused before the request"
    );

    focus.request_focus();
    assert!(
        container.rebuild(),
        "the focus dependency must wake and rebuild its bound element"
    );
    assert!(
        !container.needs_layout(),
        "a pure focus-state rebuild must not require geometry work"
    );

    assert!(
        focus.is_focused(),
        "a programmatic focus request must be applied by the next stable-tree \
         rebuild even when no layout pass follows (generation census, audit G8c)"
    );
    assert!(
        container.focused_element().is_some(),
        "the container must report the requested element as focused"
    );
}

// ---------------------------------------------------------------------
// (d) plain-field pending focus requests vs the request census
// ---------------------------------------------------------------------

/// Downstream-style focusable leaf that holds its programmatic focus
/// request in a PLAIN FIELD (no [`crate::state::FocusState`]), armed on
/// the false→true edge of a view-provided flag during recompose —
/// client-app's `ScrubCanvasElement` is exactly this shape.
#[derive(Clone)]
struct PlainFieldRequestView {
    id: ElementId,
    manual: bool,
    /// Whether the arm site honors the census contract
    /// (`kui::state::notify_focus_request_armed`). `false` models a
    /// downstream implementor unaware of the G8 gate — the debug-checked
    /// census must catch it.
    notify_census: bool,
    /// Whether the arming rebuild reports `NoChange`. The request is
    /// routing state, so the tree stays spatially stable and the
    /// rebuild's own gate drains it; no layout pass follows.
    stable: bool,
}

struct PlainFieldRequestElement {
    id: ElementId,
    was_manual: bool,
    focus_requested: bool,
    dirty: crate::component::DirtyFlags,
}

impl View for PlainFieldRequestView {
    type Element = PlainFieldRequestElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        PlainFieldRequestElement {
            id: self.id,
            was_manual: self.manual,
            focus_requested: false,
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
        if self.manual && !element.was_manual {
            element.focus_requested = true;
            if self.notify_census {
                crate::state::notify_focus_request_armed();
            }
        }
        element.was_manual = self.manual;
        element.dirty.clear_rebuild();
        if self.stable {
            RebuildOutcome::NoChange
        } else {
            RebuildOutcome::ContentChanged
        }
    }
}

impl Element for PlainFieldRequestElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(120.0, 40.0)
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

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }
}

impl Focusable for PlainFieldRequestElement {
    fn focus_behavior(&self) -> crate::interaction::FocusBehavior {
        crate::interaction::FocusBehavior::focusable()
    }

    fn pending_focus_request(&self) -> Option<crate::state::FocusRequest> {
        self.focus_requested
            .then_some(crate::state::FocusRequest::Focus)
    }

    fn clear_pending_focus_request(&mut self) {
        self.focus_requested = false;
    }
}

/// A plain-field pending focus request armed during recompose — with
/// the arm site honoring the census contract via
/// `kui::state::notify_focus_request_armed()` — must be applied by the
/// layout pass that the arming rebuild itself forces, also by a container
/// whose census is scoped to the arming thread.
#[test]
fn plain_field_focus_request_applies_after_arming_rebuild() {
    for scoped in [false, true] {
        let obs = Observable::new(false);
        let factory_obs = obs.clone();
        let leaf_id = ElementId::new();
        let (handle, tx) = test_runtime_and_channel();
        let view_factory: ViewFactory = Box::new(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let manual = ctx.read(&factory_obs);
                    Box::new(PlainFieldRequestView {
                        id: leaf_id,
                        manual,
                        notify_census: true,
                        stable: false,
                    })
                })
            }))
        });
        let mut container = ViewContainer::new(view_factory, handle, tx);
        if scoped {
            container.scope_focus_censuses_to_thread();
        }
        container.resize(Size::new(400.0, 300.0));
        container.rebuild();
        container.layout();
        // Quiet frames so any mount-frame census staleness is consumed.
        for _ in 0..2 {
            container.rebuild();
            container.layout();
        }
        assert!(
            container.focused_element().is_none(),
            "precondition: nothing focused before the flip (scoped {scoped})"
        );

        obs.set(true);
        container.rebuild();
        container.layout();

        let focused = container.focused_element().unwrap_or_else(|| {
            panic!(
                "a plain-field pending focus request armed during recompose \
                 (and notified to the census) must be applied by the layout \
                 pass its own rebuild forces (scoped {scoped})"
            )
        });
        assert_eq!(focused.element_id, leaf_id, "scoped {scoped}");
    }
}

/// Arm both focus censuses on another thread, as a concurrent test that
/// requests focus does, and return once it has. A container gated on the
/// process-wide censuses then walks its next layout for pending requests
/// and applies any it finds, notified or not.
#[cfg(debug_assertions)]
fn arm_focus_censuses_on_another_thread() {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            crate::state::notify_focus_request_armed();
            crate::state::notify_auto_focus_armed();
        });
    });
}

/// The debug-checked census catches a plain-field arm that never
/// notified: the gate would skip the request scan forever, so debug
/// builds panic at the gate instead of silently never applying focus.
/// Release builds skip the verification walk entirely (that's the
/// census-gate optimization), so the panic this asserts only exists
/// under `debug_assertions`.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "focus-request census never saw")]
fn unnotified_plain_field_focus_request_trips_debug_census_check() {
    unnotified_plain_field_focus_request(false);
}

/// The same check at the stable-rebuild gate: a request armed by a
/// rebuild that needs no layout is drained, or checked, by that rebuild.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "focus-request census never saw")]
fn unnotified_plain_field_focus_request_trips_debug_census_check_after_a_stable_rebuild() {
    unnotified_plain_field_focus_request(true);
}

/// Arm an unnotified plain-field request, by a rebuild that reports
/// `stable`, while another thread arms focus; the debug census check at
/// the gate the arming frame reaches must panic.
#[cfg(debug_assertions)]
fn unnotified_plain_field_focus_request(stable: bool) {
    let obs = Observable::new(false);
    let factory_obs = obs.clone();
    let leaf_id = ElementId::new();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let manual = ctx.read(&factory_obs);
                Box::new(PlainFieldRequestView {
                    id: leaf_id,
                    manual,
                    notify_census: false,
                    stable,
                })
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.scope_focus_censuses_to_thread();
    container.resize(Size::new(400.0, 300.0));
    container.rebuild();
    container.layout();

    // The false→true edge arms the plain-field request without notifying
    // the census, while another thread arms focus as a concurrent test
    // does. Scoped to this thread, the gate stays shut for that arm, so
    // the skipped scan's debug check finds the unnotified request.
    arm_focus_censuses_on_another_thread();
    obs.set(true);
    container.rebuild();
    if !stable {
        container.layout();
    }
    unreachable!("the unnotified request passed the census gate unchecked (stable {stable})");
}

/// Downstream-style focusable leaf arming one-shot AUTO-FOCUS from a
/// plain field (a custom `Focusable::auto_focus_pending` implementation
/// that doesn't go through the `AutoFocus` wrapper).
#[derive(Clone)]
struct PlainFieldAutoFocusView {
    id: ElementId,
    engaged: bool,
    /// Whether the arm site honors the census contract
    /// (`kui::state::notify_auto_focus_armed`).
    notify_census: bool,
}

struct PlainFieldAutoFocusElement {
    id: ElementId,
    was_engaged: bool,
    auto_focus_pending: bool,
    dirty: crate::component::DirtyFlags,
}

impl View for PlainFieldAutoFocusView {
    type Element = PlainFieldAutoFocusElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        PlainFieldAutoFocusElement {
            id: self.id,
            was_engaged: self.engaged,
            auto_focus_pending: false,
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
        if self.engaged && !element.was_engaged {
            element.auto_focus_pending = true;
            if self.notify_census {
                crate::state::notify_auto_focus_armed();
            }
        }
        element.was_engaged = self.engaged;
        element.dirty.clear_rebuild();
        RebuildOutcome::ContentChanged
    }
}

impl Element for PlainFieldAutoFocusElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::new(120.0, 40.0)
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

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }
}

impl Focusable for PlainFieldAutoFocusElement {
    fn focus_behavior(&self) -> crate::interaction::FocusBehavior {
        crate::interaction::FocusBehavior::focusable()
    }

    fn auto_focus_pending(&self) -> bool {
        self.auto_focus_pending
    }

    fn clear_auto_focus_pending(&mut self) {
        self.auto_focus_pending = false;
    }
}

/// Auto-focus twin of `plain_field_focus_request_applies_after_arming_rebuild`:
/// a plain-field auto-focus arm notified via
/// `kui::state::notify_auto_focus_armed()` applies on the layout pass
/// its own rebuild forces, also on a container scoped to the arming
/// thread.
#[test]
fn plain_field_auto_focus_applies_after_arming_rebuild() {
    for scoped in [false, true] {
        let obs = Observable::new(false);
        let factory_obs = obs.clone();
        let leaf_id = ElementId::new();
        let (handle, tx) = test_runtime_and_channel();
        let view_factory: ViewFactory = Box::new(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let engaged = ctx.read(&factory_obs);
                    Box::new(PlainFieldAutoFocusView {
                        id: leaf_id,
                        engaged,
                        notify_census: true,
                    })
                })
            }))
        });
        let mut container = ViewContainer::new(view_factory, handle, tx);
        if scoped {
            container.scope_focus_censuses_to_thread();
        }
        container.resize(Size::new(400.0, 300.0));
        container.rebuild();
        container.layout();
        for _ in 0..2 {
            container.rebuild();
            container.layout();
        }
        assert!(
            container.focused_element().is_none(),
            "precondition: nothing focused before the flip (scoped {scoped})"
        );

        obs.set(true);
        container.rebuild();
        container.layout();

        let focused = container.focused_element().unwrap_or_else(|| {
            panic!(
                "a plain-field auto-focus armed during recompose (and \
                 notified to the census) must be applied by the layout pass \
                 its own rebuild forces (scoped {scoped})"
            )
        });
        assert_eq!(focused.element_id, leaf_id, "scoped {scoped}");
    }
}

/// The debug-checked census catches a plain-field auto-focus arm that
/// never notified — same shape as the request-census check, and
/// debug-only for the same reason (release skips the verification walk).
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "arm census never saw")]
fn unnotified_plain_field_auto_focus_trips_debug_census_check() {
    let obs = Observable::new(false);
    let factory_obs = obs.clone();
    let leaf_id = ElementId::new();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let engaged = ctx.read(&factory_obs);
                Box::new(PlainFieldAutoFocusView {
                    id: leaf_id,
                    engaged,
                    notify_census: false,
                })
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.scope_focus_censuses_to_thread();
    container.resize(Size::new(400.0, 300.0));
    container.rebuild();
    container.layout();

    arm_focus_censuses_on_another_thread();
    obs.set(true);
    container.rebuild();
    container.layout();
    unreachable!("the unnotified auto-focus passed the census gate unchecked");
}

// ---------------------------------------------------------------------
// (e) overlay-request collection breadth on steady-state input frames
// ---------------------------------------------------------------------

/// Audit C-019: with one tooltip provider in a wide tree, pointer-move
/// frames must not pay an O(tree) overlay-request collection. The
/// registry fast path resolves the registered providers through
/// `id_to_path` in O(providers x depth); only inconsistency frames
/// (provider birth/death, stale paths) may fall back to the full walk.
///
/// `overlay_collect_visit_count` counts ELEMENTS visited (breadth), not
/// collection passes — the passes themselves still run twice per input
/// frame (sync + anchored refresh) and are pinned separately by (a).
#[test]
fn overlay_collect_visits_do_not_scale_with_tree_size() {
    const LEAVES: u64 = 300;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VStack::new((
            TextView::new("Hover")
                .tooltip("Plain help")
                .delay(Duration::ZERO),
            crate::component::data::ForEach::new(
                0..LEAVES,
                |i| *i,
                |_| TextView::new("leaf").frame_height(2.0),
            ),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 800.0));
    container.rebuild();
    container.layout();

    // Show the tooltip; the show frame may legitimately pay full walks
    // (provider birth is an inconsistency frame).
    container.handle_input(InputEvent::MouseMoved {
        x: 8.0,
        y: 8.0,
        timestamp: EventTimestamp::now(),
    });
    container.rebuild();
    container.layout();
    assert_eq!(container.overlay_layer().expect("layer").len(), 1);
    // One settle frame so the id-path index reflects the overlay
    // content mounted by the show frame.
    container.rebuild();
    container.layout();

    let visits_before = container.overlay_collect_visit_count();

    // Steady state: pointer moves over the anchor while the tooltip is
    // visible. Each input frame runs the declarative sync plus the
    // anchored refresh; neither may walk the whole tree.
    const FRAMES: u64 = 3;
    for i in 0..FRAMES {
        container.handle_input(InputEvent::MouseMoved {
            x: 9.0 + i as f32,
            y: 8.0,
            timestamp: EventTimestamp::now(),
        });
        container.rebuild();
        container.layout();
    }

    let visits = container.overlay_collect_visit_count() - visits_before;
    // Budget: a handful of providers (overlay host + tooltip + overlay
    // content) resolved at O(depth) each, twice per frame. The wide
    // tree's LEAVES elements must not be visited: a full walk costs
    // 300+ visits per pass, 600+ per frame.
    let budget = FRAMES * 40;
    assert!(
        visits <= budget,
        "{FRAMES} steady-state pointer-move frames visited {visits} elements \
         during overlay-request collection; expected <= {budget} (audit C-019 \
         — collection must scale with providers, not tree size)"
    );
}
