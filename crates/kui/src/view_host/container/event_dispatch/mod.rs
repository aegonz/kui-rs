//! Event dispatch routing for [`ViewContainer`].
//!
//! The dispatch pipeline is split across sibling submodules; each adds
//! its own `impl ViewContainer` block:
//!
//! - [`capture`]: pointer capture, hover lifecycle, post-layout refresh.
//! - [`focus`]: focus refresh / restore / visibility / target collection.
//! - [`keyboard_routing`]: focused-element keyboard delivery, modal
//!   escape, tab traversal.
//! - [`pointer`]: mouse moves, cursor resolution, pointer signals,
//!   element-tree routing.
//! - [`gestures`]: gesture-arena resolution.
//!
//! This module holds the three-phase dispatch core (capture → target →
//! bubble) plus the public `handle_input` entry point that the window
//! task calls per input event.

mod capture;
mod focus;
mod gestures;
mod keyboard_routing;
mod pointer;

use super::event_path::EventPath;
use super::{
    AnyElement, ElementId, EventContext, EventOutcome, EventPhase, EventTimestamp, InputEvent,
    LatchedPath, Point, PointerGestureEvent, PointerSignalEvent, ViewContainer,
};
use crate::composites::RepaintBoundaryElement;
use crate::event::{WheelSequenceEvent, WheelSequenceKind};
use crate::interaction::SessionRouting;
use crate::reactive::DirtyRegistry;

/// Route an event outcome's invalidation to the element that produced it.
///
/// Called at every dispatch site immediately after an [`AnyElement`]'s
/// handler returns. REBUILD enters the dirty registry under the exact source
/// id, so the reconciler projects the matching path instead of forcing the
/// root. The framework's PAINT contract for
/// [`EventOutcome::redraw`](crate::component::EventOutcome::redraw) (and
/// any outcome whose [`invalidation`](crate::component::EventOutcome)
/// reports `needs_paint()`) is "the handler modified visual state of
/// *this element*; invalidate its primitive cache." Before this helper
/// existed, ~50 dispatch sites relied on accidental life-support
/// (reactive `Binding` writes, per-vsync tickers, rebuild paths) to keep
/// the source element marked dirty — a custom-paint element with raw
/// fields and no ticker silently reused cached primitives across state
/// mutations.
///
/// See ADR-016 for the full PAINT-outcome contract.
///
/// Both paths are idempotent. Returns whether the delivery path must be
/// walked: the walk ([`ViewContainer::invalidate_event_boundaries`], or the
/// bubble of `dispatch_bubble_along_path`) revokes the retained captures
/// above the element and sets `descendant_needs_paint` on its ancestors, so
/// the paint mark made here stays reachable by the aggregate-gated paint
/// clear. Every caller that gets `true` owes that walk.
#[inline]
pub(super) fn route_source_invalidation(
    elem: &mut dyn AnyElement,
    outcome: &EventOutcome,
    dirty_registry: &DirtyRegistry,
) -> bool {
    if outcome.needs_rebuild() {
        dirty_registry.mark_dirty(elem.element_id());
    }
    let needs_paint = outcome.invalidation.needs_paint();
    if needs_paint && let Some(d) = elem.dirty_flags_mut() {
        d.mark_paint_covered();
    }
    needs_paint
}

#[cfg(test)]
thread_local! {
    /// Walks [`ViewContainer::invalidate_event_boundaries`] has made on
    /// this thread.
    static BOUNDARY_PATH_WALKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The capture revocation one three-phase dispatch owes, settled in a
/// single walk of its path.
///
/// A handler that asks for paint obliges the dispatch to revoke every
/// boundary between the root and itself, so the deepest request covers all
/// the others. The walk follows the frozen indices through the live tree,
/// and a handler may reorder or replace its own children, after which the
/// indices from its depth on lead elsewhere. The walk therefore runs before
/// the bubble reaches the first handler above the deepest request, while
/// the indices still lead to the elements that asked: a handler at or below
/// that depth cannot change the part of the path the walk reads. The bubble
/// only climbs from there, so every later request lies on the part already
/// walked and the event costs one walk however many handlers ask.
#[derive(Default)]
struct OwedRevocation {
    /// Deepest path depth whose handler asked for paint and that no walk
    /// has reached.
    owed: Option<usize>,
    /// Depth the walk reached. A request at or above it is covered.
    settled: Option<usize>,
}

impl OwedRevocation {
    fn request(&mut self, depth: usize) {
        if self.settled.is_none_or(|settled| depth > settled) {
            self.owed = Some(self.owed.map_or(depth, |owed| owed.max(depth)));
        }
    }

    /// Whether a handler at `depth` sits above a request still owed, and so
    /// could move the elements that asked off the path.
    fn owed_below(&self, depth: usize) -> bool {
        self.owed.is_some_and(|owed| owed > depth)
    }
}

/// Stable `&'static str` discriminant for an [`InputEvent`] variant.
///
/// Used by the cfg-gated dispatch-channel observer in `kui-test` so
/// assertions can read a human-friendly event kind without bringing the
/// full event payload into the recorder. Kept in lock-step with the
/// [`InputEvent`] enum — adding a new variant requires extending this
/// match.
#[cfg(any(test, feature = "test-introspection"))]
#[inline]
pub(super) fn input_event_kind(event: &InputEvent) -> &'static str {
    match event {
        InputEvent::MouseMoved { .. } => "MouseMoved",
        InputEvent::MouseButton { .. } => "MouseButton",
        InputEvent::PointerEntered { .. } => "PointerEntered",
        InputEvent::WindowPointerEntered { .. } => "WindowPointerEntered",
        InputEvent::MouseLeft { .. } => "MouseLeft",
        InputEvent::PointerCaptureLost { .. } => "PointerCaptureLost",
        InputEvent::Keyboard { .. } => "Keyboard",
        InputEvent::ImeComposition { .. } => "ImeComposition",
        InputEvent::ImeCommit { .. } => "ImeCommit",
        InputEvent::ImeEnabled { .. } => "ImeEnabled",
        InputEvent::ImeDisabled { .. } => "ImeDisabled",
        InputEvent::FocusGained { .. } => "FocusGained",
        InputEvent::FocusVisibilityChanged { .. } => "FocusVisibilityChanged",
        InputEvent::FocusLost { .. } => "FocusLost",
        InputEvent::WindowFocusGained { .. } => "WindowFocusGained",
        InputEvent::WindowFocusLost { .. } => "WindowFocusLost",
        InputEvent::FileDropped { .. } => "FileDropped",
    }
}

/// Stable `&'static str` discriminant for a [`PointerSignalEvent`]
/// variant, used by the cfg-gated dispatch-channel observer.
#[cfg(any(test, feature = "test-introspection"))]
#[inline]
pub(super) fn pointer_signal_kind(event: &PointerSignalEvent) -> &'static str {
    match event {
        PointerSignalEvent::Scroll { .. } => "Scroll",
    }
}

/// Stable `&'static str` discriminant for a [`PointerGestureEvent`]
/// variant, used by the cfg-gated dispatch-channel observer.
#[cfg(any(test, feature = "test-introspection"))]
#[inline]
pub(super) fn pointer_gesture_kind(event: &PointerGestureEvent) -> &'static str {
    match event {
        PointerGestureEvent::PanZoomStart { .. } => "PanZoomStart",
        PointerGestureEvent::PanZoomUpdate { .. } => "PanZoomUpdate",
        PointerGestureEvent::PanZoomEnd { .. } => "PanZoomEnd",
        PointerGestureEvent::PanZoomCancel { .. } => "PanZoomCancel",
    }
}

/// Stable `&'static str` discriminant for a [`crate::gesture::Gesture`]
/// variant, used by the cfg-gated dispatch-channel observer.
#[cfg(any(test, feature = "test-introspection"))]
#[inline]
pub(super) fn gesture_kind(gesture: &crate::gesture::Gesture) -> &'static str {
    match gesture {
        crate::gesture::Gesture::Tap { .. } => "Tap",
        crate::gesture::Gesture::Press { .. } => "Press",
        crate::gesture::Gesture::LongPress { .. } => "LongPress",
        crate::gesture::Gesture::Drag { .. } => "Drag",
    }
}

/// Walk an event's delivery path from the root after a handler on it asked
/// for paint: revoke the retained capture of every element on the path, and
/// set `descendant_needs_paint` on every element above the path's end, so
/// the paint mark [`route_source_invalidation`] made there stays reachable
/// by the aggregate-gated paint clear.
///
/// Returns `false` when the path no longer resolves to its end. The mark at
/// the end is then not covered, and the caller must disqualify the scoped
/// clear.
pub(super) fn revoke_and_aggregate_along(
    reconciler: &mut crate::reconciler::Reconciler,
    path: &[usize],
) -> bool {
    #[cfg(test)]
    BOUNDARY_PATH_WALKS.with(|walks| walks.set(walks.get() + 1));
    let Some(mut element) = reconciler.root_mut() else {
        return true;
    };
    for &index in path {
        RepaintBoundaryElement::revoke_capture_of(element);
        if let Some(flags) = element.dirty_flags_mut() {
            flags.mark_descendant_needs_paint();
        }
        let Some(child) = element.children_mut().get_mut(index) else {
            return false;
        };
        element = child.as_mut();
    }
    RepaintBoundaryElement::revoke_capture_of(element);
    true
}

impl ViewContainer {
    /// Only paint/layout outcomes walk the already resolved delivery path.
    /// The id index can be stale when dispatch recovered via a tree walk;
    /// reusing the actual path avoids another lookup, walk, or allocation.
    ///
    /// The walk revokes the retained captures along the path and sets the
    /// paint aggregate on the ancestors of its end (see
    /// [`revoke_and_aggregate_along`]). A path that no longer resolves
    /// leaves its end's mark uncovered, so it poisons the scoped clear.
    pub(super) fn invalidate_event_boundaries(
        &mut self,
        invalidate_captures: bool,
        path: &[usize],
    ) {
        if invalidate_captures && !revoke_and_aggregate_along(&mut self.reconciler, path) {
            self.poison_scoped_paint_clear();
        }
    }

    /// Revoke the captures around `source` for a route that reaches its
    /// element by id and has no delivery path: a pointer session's
    /// callbacks. The indexed path is walked as it stands. Where it no
    /// longer leads to `source` the session could not resolve its holder
    /// either, so no element under a capture was within the callback's
    /// reach.
    pub(super) fn invalidate_boundaries_around(
        &mut self,
        invalidate_captures: bool,
        source: ElementId,
    ) {
        if invalidate_captures
            && let Some(path) = self.id_to_path.get(&source)
            && !revoke_and_aggregate_along(&mut self.reconciler, path)
        {
            self.poison_scoped_paint_clear();
        }
    }

    /// Resolve a latched `(element id, cached index path)` pair to the
    /// element's CURRENT path — the capture-channel discipline applied
    /// to stateful gesture latches (audit G2): the id is the only
    /// source of truth, the path is a positional cache.
    ///
    /// Resolution order:
    /// 1. The cached path, accepted only if its leaf still IS the latched
    ///    element. This is the allocation-light steady state.
    /// 2. Fresh `path_for_id(id)`, accepted under the same identity check when
    ///    a rebuild moved the element. The id index itself can be stale when a
    ///    container mutates its subtree without reporting a change, so leaf
    ///    verification remains mandatory.
    ///
    /// `None` means the element is unreachable by both routes (gone,
    /// or displaced with a stale index): the caller must CANCEL the
    /// interaction. A miss is acceptable; delivering the rest of a
    /// gesture to whatever element now occupies the latched indices is
    /// not.
    pub(super) fn resolve_latched_target_path(
        &mut self,
        id: ElementId,
        cached: &[usize],
    ) -> Option<LatchedPath> {
        if self.leaf_id_at_path(cached) == Some(id) {
            return Some(cached.iter().copied().collect());
        }
        if let Some(fresh) = self
            .path_for_id(id)
            .map(|path| path.iter().copied().collect::<LatchedPath>())
            && self.leaf_id_at_path(&fresh) == Some(id)
        {
            return Some(fresh);
        }
        None
    }

    /// Validate an owned latched path in place, replacing it only when the
    /// element's identity moved to a different current path.
    ///
    /// Unlike [`Self::resolve_latched_target_path`], the steady state borrows
    /// the caller's existing storage instead of cloning it. This is the path
    /// used by live gesture and momentum owners, whose cached path can move
    /// directly between ownership states.
    pub(super) fn validate_latched_target_path(
        &mut self,
        id: ElementId,
        cached: &mut LatchedPath,
    ) -> bool {
        if self.leaf_id_at_path(cached) == Some(id) {
            return true;
        }
        if let Some(fresh) = self
            .path_for_id(id)
            .map(|path| path.iter().copied().collect::<LatchedPath>())
            && self.leaf_id_at_path(&fresh) == Some(id)
        {
            *cached = fresh;
            return true;
        }
        false
    }

    /// Identity of the element the index path currently resolves to,
    /// if any.
    fn leaf_id_at_path(&mut self, path: &[usize]) -> Option<ElementId> {
        self.element_at_path_mut(path)
            .map(|(elem, _)| elem.element_id())
    }

    /// Route an event using three-phase dispatch: capture → target → bubble.
    ///
    /// This implements DOM-style event propagation. Geometry is frozen
    /// once at the entry to dispatch (via [`EventPath`]) so all three
    /// phases see the same id and absolute bounds for every ancestor —
    /// no mid-dispatch tree mutation can shift the path under a phase.
    /// Element pointers are still resolved live per call so handler
    /// invocation reflects the current subtree state.
    ///
    /// 1. **Capture phase**: Event travels from root to target-1. Each
    ///    ancestor can intercept via `on_capture()`. If any returns
    ///    `StopPropagation`, the event never reaches the target.
    ///
    /// 2. **Target phase**: Event is delivered to the target via
    ///    `on_event()`. The target can handle, capture, or ignore.
    ///
    /// 3. **Bubble phase**: Event travels from target-1 back to root.
    ///    Each ancestor can react via `on_bubble()`. If any returns
    ///    `StopPropagation`, remaining ancestors won't see it.
    ///
    /// # Capture/Release Handling
    ///
    /// `Captured` and `Released` results are tracked across all phases
    /// but do NOT stop propagation. They're processed after the event
    /// completes its journey. The final combined result will include
    /// any capture/release requests.
    ///
    /// # Returns
    ///
    /// Combined EventOutcome from all phases.
    fn route_three_phase(&mut self, event: &InputEvent, path: &EventPath) -> EventOutcome {
        let mut revocation = OwedRevocation::default();
        let combined = self.deliver_three_phases(event, path, &mut revocation);
        self.settle_revocation(&mut revocation, path);
        combined
    }

    /// Revoke the captures from the root down to the deepest request still
    /// owed. Nothing is owed, and nothing walked, when no handler asked for
    /// paint.
    fn settle_revocation(&mut self, revocation: &mut OwedRevocation, path: &EventPath) {
        if let Some(depth) = revocation.owed.take() {
            self.invalidate_event_boundaries(true, path.prefix(depth));
            revocation.settled = Some(depth);
        }
    }

    /// The three phases of [`Self::route_three_phase`]. Paint requests are
    /// recorded in `revocation`; the caller settles what is still owed when
    /// the phases return.
    #[allow(clippy::too_many_lines)] // three-phase walk + per-phase handler spans
    fn deliver_three_phases(
        &mut self,
        event: &InputEvent,
        path: &EventPath,
        revocation: &mut OwedRevocation,
    ) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let request_writer = self.session_request_writer(true);
        let target_depth = path.depth();
        let target_id = match path.target_id() {
            Some(id) => id,
            None => {
                return EventOutcome::ignored();
            }
        };
        let mut combined = EventOutcome::ignored();

        // Phase 1: Capture (root → target-1) using frozen ancestor geometry.
        for depth in 0..target_depth {
            let frozen = path.node_at(depth);
            let prefix = path.prefix(depth);
            if let Some((elem, _live_bounds)) = self.element_at_path_mut(prefix) {
                let current_id = frozen.id;
                let capture_ctx = EventContext::new(EventPhase::Capture, target_id)
                    .with_current_opt(current_id)
                    .with_session_requests(request_writer.clone());
                let result = { elem.on_capture(event, &capture_ctx, frozen.bounds) };
                if route_source_invalidation(elem, &result, &dirty_registry) {
                    revocation.request(depth);
                }
                #[cfg(any(test, feature = "test-introspection"))]
                self.record_dispatch(
                    current_id,
                    super::DispatchChannel::Capture,
                    input_event_kind(event),
                );
                combined = combined.or(result);
                if result.stops_propagation() {
                    return combined;
                }
            }
        }

        // Phase 2: Target.
        let target_frozen = path.node_at(target_depth);
        let target_indices = path.target_indices();
        let target_result =
            if let Some((elem, _live_bounds)) = self.element_at_path_mut(target_indices) {
                let current_id = target_frozen.id;
                let target_ctx = EventContext::new(EventPhase::Target, target_id)
                    .with_current_opt(current_id)
                    .with_session_requests(request_writer.clone());
                let outcome = { elem.on_event(event, &target_ctx, target_frozen.bounds) };
                if route_source_invalidation(elem, &outcome, &dirty_registry) {
                    revocation.request(target_depth);
                }
                #[cfg(any(test, feature = "test-introspection"))]
                self.record_dispatch(
                    current_id,
                    super::DispatchChannel::Event,
                    input_event_kind(event),
                );
                outcome
            } else {
                EventOutcome::ignored()
            };
        combined = combined.or(target_result);

        if target_result.stops_propagation() {
            return combined;
        }

        // Phase 3: Bubble (target-1 → root) using frozen ancestor geometry.
        for depth in (0..target_depth).rev() {
            let frozen = path.node_at(depth);
            let prefix = path.prefix(depth);
            if revocation.owed_below(depth) {
                self.settle_revocation(revocation, path);
            }
            if let Some((elem, _live_bounds)) = self.element_at_path_mut(prefix) {
                let current_id = frozen.id;
                let bubble_ctx = EventContext::new(EventPhase::Bubble, target_id)
                    .with_current_opt(current_id)
                    .with_session_requests(request_writer.clone());
                let result = { elem.on_bubble(event, &bubble_ctx, frozen.bounds) };
                if route_source_invalidation(elem, &result, &dirty_registry) {
                    revocation.request(depth);
                }
                #[cfg(any(test, feature = "test-introspection"))]
                self.record_dispatch(
                    current_id,
                    super::DispatchChannel::Bubble,
                    input_event_kind(event),
                );
                combined = combined.or(result);
                if result.stops_propagation() {
                    break;
                }
            }
        }

        combined
    }

    /// Build the frozen [`EventPath`] for `target_path` and route
    /// through three-phase dispatch. Returns `EventOutcome::ignored()`
    /// if the path no longer resolves to a live element.
    ///
    /// `expected_target` is the element id the caller's hit-test entry /
    /// hover cache claims lives at `target_path`; `build_event_path`
    /// verifies the resolved leaf against it and re-resolves on mismatch
    /// so a stale positional path can never deliver the event to a
    /// different element (audit G1 step 1).
    fn dispatch_three_phase_at(
        &mut self,
        event: &InputEvent,
        target_path: &[usize],
        expected_target: Option<ElementId>,
    ) -> EventOutcome {
        match self.build_event_path(target_path, expected_target) {
            Some(path) => self.route_three_phase(event, &path),
            None => EventOutcome::ignored(),
        }
    }

    /// Handle an input event from the event loop.
    ///
    /// This routes events through the centralized interaction system:
    /// 1. If an element has capture, route directly to it
    /// 2. Check overlays first (blocking overlays absorb events)
    /// 3. Route to element tree with centralized hover tracking
    ///
    /// # Rebuild Triggering
    ///
    /// This method does NOT set `needs_rebuild`. Explicit reactive scopes read
    /// their exact state dependencies. When callbacks update state via `set()`,
    /// the retained scope's ID is marked dirty in `DirtyRegistry`; `rebuild()`
    /// then reconciles that scope.
    ///
    /// Returns true if the event was handled.
    pub fn handle_input(&mut self, event: InputEvent) -> bool {
        self.handle_input_outcome(event).is_handled()
    }

    /// Dispatch one stateless wheel / precision-scroll sample through the
    /// deepest-to-root signal walk. Every sample is hit-tested at its current
    /// position; target latching is reserved for pointer gestures.
    pub fn handle_pointer_signal_input(&mut self, event: PointerSignalEvent) -> EventOutcome {
        profiling::scope!("ViewContainer::handle_pointer_signal_input");
        // Event dispatch can mutate overlay-relevant element state without
        // a recompose (audit G8) — sync declarative overlays next frame.
        self.overlay_sync_pending = true;
        // A handler can set paint flags outside the registry and the paint
        // outcome, with no ancestor aggregate; only then must the next clear
        // be the full walk (audit I2).
        let marks_before = crate::component::uncovered_paint_marks();
        let result = self.route_pointer_signal_event(&event);
        self.poison_scoped_paint_clear_if_marked_since(marks_before);
        result
    }

    /// Dispatch a stateful pointer-gesture event (trackpad pan/zoom
    /// lifecycle) through the latched gesture channel.
    ///
    /// Unlike [`Self::handle_pointer_signal_input`], the gesture
    /// channel hit-tests only at `PanZoomStart`. The resulting target
    /// path is cached on the container and reused for every
    /// `PanZoomUpdate` regardless of cursor position. `PanZoomEnd` and
    /// `PanZoomCancel` clear the cache after dispatching one final event. See
    /// ADR-015.
    pub fn handle_pointer_gesture_input(&mut self, event: PointerGestureEvent) -> EventOutcome {
        profiling::scope!("ViewContainer::handle_pointer_gesture_input");
        // See `handle_pointer_signal_input` — events mutate element state
        // outside recompose (audit G8) and handlers can set paint flags
        // without aggregates (audit I2).
        self.overlay_sync_pending = true;
        let marks_before = crate::component::uncovered_paint_marks();
        let result = self.route_pointer_gesture_from(super::GestureSource::Independent, &event);
        self.apply_event_result(&result);
        self.poison_scoped_paint_clear_if_marked_since(marks_before);
        result
    }

    /// Dispatch one host-identified direct-wheel or OS-momentum phase while
    /// preserving its sequence provenance through container routing.
    pub fn handle_wheel_sequence_input(&mut self, event: WheelSequenceEvent) -> EventOutcome {
        profiling::scope!("ViewContainer::handle_wheel_sequence_input");
        self.overlay_sync_pending = true;
        let marks_before = crate::component::uncovered_paint_marks();
        let result = self.route_wheel_sequence(&event);
        self.apply_event_result(&result);
        self.poison_scoped_paint_clear_if_marked_since(marks_before);
        result
    }

    /// Handle an input event and return the structured framework work it
    /// requested.
    ///
    /// Older callers can use [`Self::handle_input`] when they only need a
    /// boolean. The window task consumes this richer result so paint-only,
    /// layout, hit-test, accessibility, and future frame-callback work can be
    /// scheduled independently.
    pub fn handle_input_outcome(&mut self, event: InputEvent) -> EventOutcome {
        profiling::scope!("ViewContainer::handle_input_outcome");
        let may_elect = matches!(event, InputEvent::MouseButton { pressed: true, .. });
        self.begin_session_request_scope(may_elect);
        // Event dispatch is the mark-free channel through which overlay-
        // relevant element state mutates (hover flags, follow-cursor
        // anchor points), so the next `rebuild()` must run the
        // declarative overlay sync even if it has no recompose work
        // (audit G8). Pure paint ticks — the skip target — dispatch no
        // events, so they are unaffected. The dispatch's automatic paint
        // marks (ADR-016) set the ancestor aggregate along the delivery
        // path, so they leave the scoped paint-flag clear sound; a handler
        // that marks its flags itself does not, and only then must the next
        // clear be the full walk (audit I2).
        self.overlay_sync_pending = true;
        let marks_before = crate::component::uncovered_paint_marks();
        let result = self.route_event(&event);
        let dismiss_changed = self.process_overlay_dismiss_requests();
        self.poison_scoped_paint_clear_if_marked_since(marks_before);

        if dismiss_changed {
            result.or(EventOutcome::layout())
        } else {
            result
        }
    }

    /// Route an event through the interaction system.
    ///
    /// Routing order:
    /// 1. Track window focus and apply lifecycle/keyboard gates.
    /// 2. Repair any pre-existing exclusive-session/capture conflict.
    /// 3. Route an active Exclusive session before gesture recognition.
    /// 4. Process the gesture arena (which may suppress raw routing).
    /// 5. Route a Cooperative session and/or captured element.
    /// 6. Resolve centralized hover, then use the unified overlay/user-tree
    ///    three-phase fallback and its post-walk focus/dismissal effects.
    fn route_event(&mut self, event: &InputEvent) -> EventOutcome {
        // Identity-latched owners survive reconciliation, but their current
        // paths cannot be paired with pre-layout child slots. Complete the
        // already-pending layout before pointer delivery (or terminal window
        // teardown) so session/capture handlers receive coherent bounds.
        if !self.live_tree_spatial_geometry_is_sound()
            && (self.interaction_state.current_session().is_some()
                || self.interaction_state.captured().is_some())
            && (event.is_pointer_event() || matches!(event, InputEvent::WindowFocusLost { .. }))
        {
            self.complete_pending_layout_for_identity_geometry();
        }

        // Offset-only scrolling can shift cached bounds without running
        // layout. Refresh lazily immediately before the next positional query,
        // rather than rebuilding both spatial trees at the end of every wheel
        // tick when no subsequent pointer event may arrive.
        // An exclusive session already owns MouseMoved and its matching
        // release. Move-time active/passive hover maintenance chooses the
        // authoritative live frame itself (or safely misses while topology
        // awaits layout), so materializing both R-trees here would do no
        // routing work and would be repeated again after every drag layout.
        let exclusive_session_owns_event =
            self.interaction_state
                .current_session()
                .is_some_and(|session| {
                    session.routing == SessionRouting::Exclusive
                        && match event {
                            InputEvent::MouseMoved { .. } => true,
                            InputEvent::MouseButton {
                                button,
                                pressed: false,
                                ..
                            } => {
                                session.pointer == crate::gesture::PointerId::mouse_button(*button)
                            }
                            _ => false,
                        }
                });
        if event.position().is_some()
            && !exclusive_session_owns_event
            && self.live_tree_spatial_geometry_is_sound()
        {
            self.rebuild_spatial_index();
        }

        // For MouseMoved we always need to resolve the OS cursor, regardless
        // of which router (main tree, blocking overlay, non-blocking overlay,
        // captured element) ends up handling the event. Track the position
        // up-front and resolve the cursor at the end.
        let move_pos = if let InputEvent::MouseMoved { x, y, .. } = event {
            let pos = Point::new(*x, *y);
            self.interaction_state.set_cursor_position(Some(pos));
            Some(pos)
        } else {
            None
        };

        // Repair any pre-existing dual ownership before terminal routing can
        // end the exclusive session and make the violation undiscoverable.
        let pre_route_cleanup = if self.active_session_routing() == Some(SessionRouting::Exclusive)
            && self.interaction_state.captured().is_some()
        {
            self.release_capture_for_exclusive_session()
        } else {
            None
        };
        if let Some(outcome) = pre_route_cleanup {
            self.apply_event_result(&outcome);
        }

        let mut result = pre_route_cleanup
            .unwrap_or_else(EventOutcome::ignored)
            .or(self.route_event_inner(event));

        // A custom pointer path cannot leave an already-active exclusive
        // session sharing element capture after dispatch. Repair and notify
        // before draining any new session request from this event.
        if self.active_session_routing() == Some(SessionRouting::Exclusive)
            && self.interaction_state.captured().is_some()
            && let Some(cleanup_outcome) = self.release_capture_for_exclusive_session()
        {
            self.apply_event_result(&cleanup_outcome);
            result = result.or(cleanup_outcome);
        }

        // Resolve the container-local request generation before returning.
        // Doing this before cursor resolution lets a freshly promoted session
        // pin the cursor on the initiating event itself.
        if let Some(promotion_outcome) = self.finish_session_request_scope(event.timestamp()) {
            result = result.or(promotion_outcome);
        }

        // Resolve the OS cursor for `MouseMoved`. Skip the walk when neither
        // the position nor the dirty flag changed — sub-ms saved per move at
        // high event rates, and lets repeated re-deliveries at the same
        // position become free.
        if let Some(pos) = move_pos {
            let dirty = self.interaction_state.take_cursor_dirty();
            let position_changed =
                self.interaction_state.last_resolved_cursor_position() != Some(pos);
            if dirty || position_changed {
                self.resolve_cursor(pos);
            }
        }

        result
    }

    pub(crate) fn route_pointer_signal_event(
        &mut self,
        event: &PointerSignalEvent,
    ) -> EventOutcome {
        let (x, y) = event.position();
        let cancellation = self.cancel_wheel_pointer_gesture(Point::new(x, y), event.timestamp());
        self.clear_wheel_continuation();
        let result = cancellation.or(self.route_pointer_signal(event));
        self.apply_event_result(&result);
        result
    }

    #[cfg(test)]
    pub(crate) fn route_pointer_gesture_event(
        &mut self,
        event: &PointerGestureEvent,
    ) -> EventOutcome {
        let result = self.route_pointer_gesture_from(super::GestureSource::Independent, event);
        self.apply_event_result(&result);
        result
    }

    fn route_wheel_sequence(&mut self, event: &WheelSequenceEvent) -> EventOutcome {
        match &event.kind {
            WheelSequenceKind::Direct(gesture) => {
                self.route_pointer_gesture_from(super::GestureSource::Wheel(event.id), gesture)
            }
            WheelSequenceKind::Momentum(momentum) => self.route_momentum_phase(event.id, momentum),
        }
    }

    fn route_event_inner(&mut self, event: &InputEvent) -> EventOutcome {
        if let Some(outcome) = self.handle_window_lifecycle_event(event) {
            return outcome;
        }

        // Gate keyboard input when window not focused.
        if event.is_keyboard_event() && !self.interaction_state.is_window_focused() {
            return EventOutcome::ignored();
        }

        if event.is_keyboard_event() {
            return self.route_keyboard_event(event);
        }

        // Exclusive sessions are the sole positional owner. They receive
        // moves and their matching release before the initiating press can
        // produce any further gestures or tree delivery.
        if let Some(outcome) = self.route_exclusive_session(event) {
            return outcome;
        }

        // GESTURE PROCESSING: Process pointer events through gesture arena.
        // If a gesture is recognized and handled, suppress raw event
        // ROUTING — but never the end-of-interaction bookkeeping the raw
        // release path owns (audit C-007): the active session still ends
        // and held pointer capture still auto-releases on pointer-up, or
        // a tap-handling ancestor wedges the session-starting control
        // (stuck cursor locks, phantom drag commits, the leaked capture
        // eating the next press).
        if event.is_pointer_event() && self.process_gestures(event) {
            return self.finish_interaction_on_claimed_release(event);
        }

        if let Some(outcome) = self.route_cooperative_session_or_captured(event) {
            return outcome;
        }

        // Handle MouseMoved with centralized hover tracking.
        if let InputEvent::MouseMoved { x, y, .. } = event {
            return self.handle_mouse_moved(*x, *y);
        }

        self.route_to_element_tree_fallback(event)
    }

    /// Run the end-of-interaction obligations for a pointer release whose
    /// raw routing was suppressed by a handled gesture (audit C-007).
    ///
    /// A handled gesture short-circuits raw ROUTING only — the
    /// three-phase walk, captured-element delivery, session move
    /// dispatch. The obligations the raw release path owns still run on
    /// every pointer-up:
    ///
    /// - The active session ends with
    ///   [`SessionEndReason::PointerUpClaimed`](crate::interaction::SessionEndReason)
    ///   so commit-on-release handlers clean up without re-firing the
    ///   action the claiming gesture handler owns (the naive `PointerUp`
    ///   end would make every `Checkbox::with_label` box click toggle
    ///   twice — a net no-op).
    /// - Held pointer capture auto-releases, matching
    ///   `route_to_captured_element`'s silent button-up release arm and
    ///   DOM semantics (pointer capture is released on pointerup
    ///   regardless of listener outcomes). This runs AFTER
    ///   `process_gestures`, so even a capture request granted by a
    ///   gesture on this same release cannot outlive the pointer-up.
    ///   No `PointerCaptureLost` is synthesized: the gesture channel
    ///   already delivered the press lifecycle, and the session's
    ///   `on_end` owns the holder's cleanup.
    ///
    /// Runs exactly once per event: this claimed branch returns before
    /// `route_cooperative_session_or_captured`, and the raw path's
    /// `maybe_end_session_on_release` is only reachable when
    /// `process_gestures` returned `false` — the two session-end sites
    /// are mutually exclusive for a given event (and both drain the
    /// session `Option`, so a double end is structurally a no-op).
    ///
    /// Press-time obligations skipped by a handled press gesture
    /// (focus-on-press, popup light-dismiss, barrier press-cancel) are
    /// NOT restored here — that sub-case requires the deepest hit-test
    /// element to handle `Press::Started` (a bare `Pressable` leaf) and
    /// is tracked separately under audit C-007.
    fn finish_interaction_on_claimed_release(&mut self, event: &InputEvent) -> EventOutcome {
        let InputEvent::MouseButton {
            button,
            pressed: false,
            x,
            y,
            ..
        } = event
        else {
            return EventOutcome::handled();
        };
        let end_outcome = self.maybe_end_session_on_claimed_release(*button, Point::new(*x, *y));
        if let Some(outcome) = end_outcome {
            self.apply_event_result(&outcome);
        }
        if self.interaction_state.captured().is_some() {
            self.interaction_state.release_capture();
        }
        end_outcome.map_or_else(EventOutcome::handled, |outcome| {
            EventOutcome::handled().or(outcome)
        })
    }

    /// Handle the four window-lifecycle events
    /// (`WindowFocusGained`, `WindowFocusLost`, `WindowPointerEntered`,
    /// `MouseLeft`) that may short-circuit the rest of the dispatch
    /// pipeline. Returns `Some` if the event is fully handled at this
    /// stage; `None` to fall through.
    fn handle_window_lifecycle_event(&mut self, event: &InputEvent) -> Option<EventOutcome> {
        match event {
            InputEvent::WindowFocusGained { timestamp } => {
                self.interaction_state.set_window_focused(true);
                let result = self.handle_window_pointer_entered(*timestamp);
                if result.is_handled() {
                    return Some(result);
                }
                None
            }
            InputEvent::WindowFocusLost { timestamp } => {
                self.interaction_state.set_window_focused(false);
                let blur_cursor = self
                    .interaction_state
                    .cursor_position()
                    .or_else(|| {
                        self.interaction_state
                            .current_session()
                            .map(|session| session.origin)
                    })
                    .unwrap_or(Point::ZERO);
                // End every stateful pointer channel before clearing its
                // identity latch. Cancellation callbacks retain their
                // invalidation/focus/accessibility effects, but this top-level
                // scope is terminal and cannot elect replacement ownership.
                let session_outcome = self.maybe_end_session_on_window_blur();
                let gesture_outcome = self.cancel_active_gesture_lifecycle();
                let pointer_gesture_outcome =
                    self.cancel_active_pointer_gesture(blur_cursor, *timestamp);
                self.clear_wheel_continuation();
                let pointer_target_outcome = self.teardown_window_pointer_targets(true, *timestamp);
                let teardown_outcome = session_outcome
                    .unwrap_or_else(EventOutcome::ignored)
                    .or(gesture_outcome)
                    .or(pointer_gesture_outcome)
                    .or(pointer_target_outcome);
                self.apply_event_result(&teardown_outcome);

                // Clear pointer-position-derived cursor state, but preserve
                // element focus while the OS window is inactive.
                self.clear_cursor_target();
                self.interaction_state.request_cursor_reapply();
                self.request_redraw();
                // Preserve the prior element-tree notification while also
                // surfacing any attributed session-end invalidation. Blur is
                // a terminal ownership boundary: requests submitted by
                // on_end, capture-loss, hover-loss, or the fallback walk are
                // cancelled here so the outer dispatch shell cannot promote a
                // fresh session after teardown.
                let routed = self.route_to_element_tree_fallback(event);
                Some(teardown_outcome.or(routed))
            }
            InputEvent::WindowPointerEntered { timestamp } => {
                Some(self.handle_window_pointer_entered(*timestamp))
            }
            InputEvent::MouseLeft { timestamp } => Some(self.handle_mouse_left(*timestamp)),
            _ => None,
        }
    }

    /// Tear down hover / capture / gesture state when the pointer
    /// leaves the window, unless an active pointer session is
    /// suppressing the OS-confined cursor's racy `MouseLeft`.
    fn handle_mouse_left(&mut self, timestamp: EventTimestamp) -> EventOutcome {
        let cursor = self
            .interaction_state
            .cursor_position()
            .unwrap_or(Point::ZERO);
        // Direct wheel and continuation ownership are window-local and must
        // end even when an active pointer session suppresses hover teardown.
        let pointer_gesture_outcome = self.cancel_active_pointer_gesture(cursor, timestamp);
        self.clear_wheel_continuation();
        // While a pointer session is active the OS cursor is
        // confined to the window (see `apply_pointer_grab_if_changed`
        // in `app::window_task`). Any `MouseLeft` that races
        // through the channel right after session start would
        // otherwise tear down hover + gesture state mid-drag.
        if self.has_active_session() {
            let outcome = EventOutcome::handled().or(pointer_gesture_outcome);
            self.apply_event_result(&outcome);
            return outcome;
        }
        let gesture_outcome = self.cancel_active_gesture_lifecycle();
        let pointer_target_outcome = self.teardown_window_pointer_targets(false, timestamp);
        let teardown_outcome = EventOutcome::handled()
            .or(gesture_outcome)
            .or(pointer_gesture_outcome)
            .or(pointer_target_outcome);
        self.apply_event_result(&teardown_outcome);
        self.clear_cursor_target();
        self.interaction_state.request_cursor_reapply();
        // Request redraw for visual state change (hover removal).
        self.request_redraw();
        teardown_outcome
    }

    /// KEYBOARD ROUTING: Resolve native-style commands before Tab
    /// traversal, then route raw keyboard events only to the focused
    /// element. The unified focus chain (built by `collect_focus_targets`)
    /// honors `FocusBehavior::ScopeRoot` on modal barriers so Tab cannot
    /// leak out of an open modal.
    fn route_keyboard_event(&mut self, event: &InputEvent) -> EventOutcome {
        // Esc-to-dismiss runs before traversal/focused routing. The topmost
        // overlay alone decides whether dismissal occurs; an opt-out routes
        // Esc normally and never punches through to a lower route.
        if self.handle_overlay_escape(event) {
            return EventOutcome::handled();
        }
        // A focused text input sees editing keys BEFORE ancestor commands.
        //
        // Command-first is inverted relative to every reference platform (DOM
        // dispatches `keydown` to the focused element before any accelerator
        // table; AppKit gives the first responder `keyDown:` before
        // `performKeyEquivalent:`; Compose runs `onKeyEvent` down the focus
        // chain first). The inversion is invisible while every app command is
        // `CommandScope::Focused` — a focused field is off the declaring
        // provider's path, so nothing competes. It becomes destructive the
        // moment a command widens to `Scene`/`Window`/`Application`, at which
        // point an ancestor's `Home`/arrow binding silently steals caret
        // navigation out of the field the user is typing in.
        //
        // Narrow by design: only while `accepts_text_input()` (text fields and
        // future editable surfaces), and only for keys that are *editing*
        // keys. Activation keys on buttons keep today's command-first order —
        // widening that is the full I4 reorder and is deliberately not done
        // here.
        if self.focused_element_accepts_text_input() && Self::is_text_editing_key(event) {
            self.refresh_focus_path_after_layout();
            if self.cached_focus_path.is_some() {
                let focused_result = self.route_keyboard_to_focused(event);
                if focused_result.is_handled() {
                    self.apply_event_result(&focused_result);
                    return focused_result;
                }
            }
        }

        let command_result = self.route_keyboard_command(event);
        if command_result.is_handled() {
            self.apply_event_result(&command_result);
            return command_result;
        }
        if self.handle_tab_traversal(event) {
            return EventOutcome::handled();
        }
        self.refresh_focus_path_after_layout();
        let focused_result = if self.cached_focus_path.is_some() {
            self.route_keyboard_to_focused(event)
        } else {
            EventOutcome::ignored()
        };
        let result = if focused_result.is_ignored() {
            focused_result.or(self.route_unhandled_scroll_key(event))
        } else {
            focused_result
        };
        self.apply_event_result(&result);
        result
    }

    /// EXCLUSIVE SESSION ROUTING: moves update passive hover before going
    /// directly to the session. A matching button release ends and consumes
    /// the interaction before the gesture arena/tree can observe it.
    fn route_exclusive_session(&mut self, event: &InputEvent) -> Option<EventOutcome> {
        if self.active_session_routing() != Some(SessionRouting::Exclusive)
            || !event.is_pointer_event()
        {
            return None;
        }
        if let InputEvent::MouseMoved { x, y, .. } = event {
            self.handle_passive_hover_moved(*x, *y);
            self.dispatch_active_hover_transition_at(*x, *y);
            let outcome = self.route_session_move(*x, *y);
            self.apply_event_result(&outcome);
            return Some(outcome);
        }

        if let InputEvent::MouseButton {
            button,
            pressed: false,
            x,
            y,
            ..
        } = event
            && let Some(outcome) = self.maybe_end_session_on_release(*button, Point::new(*x, *y))
        {
            self.apply_event_result(&outcome);
            return Some(outcome);
        }

        None
    }

    /// COOPERATIVE SESSION + CAPTURE ROUTING: after gesture recognition,
    /// an active cooperative session drives pointer moves and merges its
    /// matching-release end outcome with captured-element delivery. Otherwise,
    /// pointer events go to the captured
    /// element (which may live in the user view or in an overlay subtree
    /// — `path_for_id(captured_id)` resolves uniformly across both).
    /// Returns `Some` if either path consumed the event; `None` to fall
    /// through to MouseMoved / tree routing.
    fn route_cooperative_session_or_captured(
        &mut self,
        event: &InputEvent,
    ) -> Option<EventOutcome> {
        let session_end = if self.active_session_routing() == Some(SessionRouting::Cooperative)
            && event.is_pointer_event()
        {
            if let InputEvent::MouseMoved { x, y, .. } = event {
                self.handle_passive_hover_moved(*x, *y);
                self.dispatch_active_hover_transition_at(*x, *y);
                let result = self.route_session_move(*x, *y);
                self.apply_event_result(&result);
                return Some(result);
            }
            if let InputEvent::MouseButton {
                button,
                pressed: false,
                x,
                y,
                ..
            } = event
            {
                // Fall through to capture routing so any held pointer
                // capture is also released by the standard pipeline; the
                // dispatcher reports the event as handled (the session
                // consumed the release semantically, even if the captured
                // element ignores the post-session release event).
                self.maybe_end_session_on_release(*button, Point::new(*x, *y))
            } else {
                None
            }
        } else {
            None
        };

        if let Some(outcome) = session_end {
            self.apply_event_result(&outcome);
        }

        if self.interaction_state.captured().is_some() && event.is_pointer_event() {
            // Hover follows the cursor independent of capture. Web/Flutter/
            // SwiftUI all keep hover signal active during a press-drag so
            // tooltip dismissal and hover chrome reflect cursor position.
            // Without this, the passive-hover tracker pins at press-time
            // and tooltips persist until the user re-hovers their anchor.
            if let InputEvent::MouseMoved { x, y, .. } = event {
                self.handle_passive_hover_moved(*x, *y);
                self.dispatch_active_hover_transition_at(*x, *y);
            }
            let captured = self.route_to_captured_element(event);
            return Some(
                session_end
                    .unwrap_or_else(EventOutcome::ignored)
                    .or(captured),
            );
        }

        session_end
    }

    /// Fallback path: route the event to the element tree (covering
    /// user view + layer + barriers + overlay content) via the unified
    /// spatial index. Pointer-driven dismissal of non-blocking overlays
    /// runs *after* the walk and is suppressed when an ancestor's
    /// `on_capture` claimed the press — side effects of a press follow
    /// event delivery, not hit-test geometry.
    fn route_to_element_tree_fallback(&mut self, event: &InputEvent) -> EventOutcome {
        let result = self.route_to_element_tree_with_capture(event);
        if !result.stops_propagation() {
            self.request_non_blocking_overlay_dismiss_for_pointer(event);
        }
        self.apply_event_result(&result);
        result
    }
}

/// Build a target-phase [`EventContext`] for a dispatcher-synthesized
/// notification (MouseLeft, PointerCaptureLost, PointerEntered, …) sent
/// directly to an element.
///
/// These notifications don't have a "target id" in the user-event sense —
/// the element is being told something about its own state. We use the
/// element's own id when known, falling back to a placeholder so the
/// shape of [`EventContext`] (which requires a non-optional `target_id`)
/// remains uniform; recipients of these events do not consult `target_id`.
fn synthetic_target_ctx(
    elem_id: Option<crate::interaction::ElementId>,
    request_writer: Option<crate::interaction::SessionRequestWriter>,
) -> EventContext {
    let id = elem_id.unwrap_or(crate::interaction::ElementId::from_raw(0));
    EventContext::new(EventPhase::Target, id)
        .with_current_opt(elem_id)
        .with_session_requests(request_writer)
}

#[cfg(test)]
mod invalidation_tests {
    use super::*;
    use crate::component::{Element, Empty, View};
    use crate::environment::Environment;

    #[test]
    fn rebuild_outcome_routes_only_its_exact_source_id() {
        let environment = Environment::new();
        let mut build_ctx = crate::component::BuildContext::new(&environment);
        let mut source = Empty.build(&mut build_ctx);
        let source_id = Element::element_id(&source);
        let unrelated = ElementId::new();
        let registry = DirtyRegistry::new();

        route_source_invalidation(&mut source, &EventOutcome::rebuild(), &registry);

        assert!(registry.is_dirty(source_id));
        assert!(!registry.is_dirty(unrelated));
    }
}

#[cfg(test)]
mod three_phase_revocation_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::component::{
        AnyView, BuildContext, Element, ElementNode, Empty, EventHandler, LayoutCtx, View,
        VisualModifiers,
    };
    use crate::layout::{BoxConstraints, Rect, Size};
    use crate::reconciler::Reconciler;
    use crate::render::{BoundaryCaptureId, Primitive, RenderContext};
    use crate::style::Color;

    const BEFORE: Color = Color::RED;
    const AFTER: Color = Color::GREEN;

    /// What a station does in each phase it is reached in.
    #[derive(Clone, Copy, Default)]
    struct Answers {
        capture: bool,
        target: bool,
        bubble: bool,
        /// In the bubble phase, exchange the two children and ask for
        /// layout, the way a container that reorders in place does.
        swap_children_on_bubble: bool,
        /// A phase it answers also ends the dispatch there.
        stops_propagation: bool,
    }

    /// Paints one rect in its current colour, then its children. A phase it
    /// answers recolours it and asks for paint.
    #[derive(Clone)]
    struct Station<C> {
        id: ElementId,
        answers: Answers,
        renders: Arc<AtomicUsize>,
        child: C,
    }

    struct StationElement {
        id: ElementId,
        answers: Answers,
        renders: Arc<AtomicUsize>,
        colour: Color,
        /// The station's child, then a filler it can be exchanged with.
        children: Vec<ElementNode>,
        bounds: Vec<Rect>,
    }

    impl<C: View> View for Station<C> {
        type Element = StationElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            StationElement {
                id: self.id,
                answers: self.answers,
                renders: Arc::clone(&self.renders),
                colour: BEFORE,
                children: vec![self.child.build_any(ctx), Empty.build_any(ctx)],
                bounds: vec![Rect::ZERO; 2],
            }
        }

        // Reconciles the child as every wrapper does: the reconcile that
        // mounts the tree is what settles the boundaries below, and a
        // boundary no reconcile has reached never replays.
        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            Reconciler::reconcile_any_with_outcome(&self.child, element.children[0].as_mut(), ctx)
                .0
                .any_change()
        }
    }

    impl StationElement {
        fn answer(&mut self, answers: bool) -> EventOutcome {
            if answers {
                self.colour = AFTER;
                if self.answers.stops_propagation {
                    EventOutcome::redraw().stop_propagation()
                } else {
                    EventOutcome::redraw()
                }
            } else {
                EventOutcome::ignored()
            }
        }
    }

    impl Element for StationElement {
        fn element_id(&self) -> ElementId {
            self.id
        }

        fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
            for (child, bounds) in self.children.iter_mut().zip(&mut self.bounds) {
                let size = ctx.layout_child(child, constraints, true);
                *bounds = Rect::new(Point::ZERO, size);
            }
            constraints.constrain(Size::new(40.0, 40.0))
        }

        fn render(&self, ctx: &mut RenderContext, _: Size) {
            self.renders.fetch_add(1, Ordering::Relaxed);
            ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 4.0, 4.0), self.colour);
            for (child, bounds) in self.children.iter().zip(&self.bounds) {
                child.render(ctx, bounds.size);
            }
        }

        fn children(&self) -> &[ElementNode] {
            &self.children
        }

        fn children_mut(&mut self) -> &mut [ElementNode] {
            &mut self.children
        }

        fn cached_child_bounds(&self) -> &[Rect] {
            &self.bounds
        }

        fn as_event_handler(&self) -> Option<&dyn EventHandler> {
            Some(self)
        }

        fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
            Some(self)
        }
    }

    impl EventHandler for StationElement {
        fn on_capture(&mut self, _: &InputEvent, _: &EventContext, _: Rect) -> EventOutcome {
            self.answer(self.answers.capture)
        }

        fn on_event(&mut self, _: &InputEvent, _: &EventContext, _: Rect) -> EventOutcome {
            self.answer(self.answers.target)
        }

        fn on_bubble(&mut self, _: &InputEvent, _: &EventContext, _: Rect) -> EventOutcome {
            if self.answers.swap_children_on_bubble {
                self.children.swap(0, 1);
                self.bounds.swap(0, 1);
                return EventOutcome::layout();
            }
            self.answer(self.answers.bubble)
        }
    }

    /// outer station / boundary / middle station / boundary / inner station:
    /// the outer boundary holds the middle and inner stations' paint, the
    /// inner boundary the inner station's.
    struct Rig {
        container: ViewContainer,
        inner: ElementId,
        /// Render counts of the outer, middle and inner station.
        renders: [Arc<AtomicUsize>; 3],
        _runtime: tokio::runtime::Runtime,
    }

    impl Rig {
        fn new(outer: Answers, middle: Answers, inner: Answers) -> Self {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let renders: [Arc<AtomicUsize>; 3] = Default::default();
            let inner_id = ElementId::new();
            let view = Station {
                id: ElementId::new(),
                answers: outer,
                renders: Arc::clone(&renders[0]),
                child: Station {
                    id: ElementId::new(),
                    answers: middle,
                    renders: Arc::clone(&renders[1]),
                    child: Station {
                        id: inner_id,
                        answers: inner,
                        renders: Arc::clone(&renders[2]),
                        child: Empty,
                    }
                    .repaint_boundary(),
                }
                .repaint_boundary(),
            };
            let mut container = ViewContainer::new(
                Box::new(move || Box::new(view.clone()) as Box<dyn AnyView>),
                runtime.handle().clone(),
                crate::app::wake::WakeSlot::new(),
            );
            container.resize(Size::new(80.0, 60.0));
            container.rebuild();
            container.layout();
            let mut rig = Self {
                container,
                inner: inner_id,
                renders,
                _runtime: runtime,
            };
            let (first, colours) = rig.frame();
            assert_eq!(colours, [BEFORE; 3]);
            assert_eq!(rig.frame().0, first, "an untouched frame replays");
            rig
        }

        /// Run the frame the container asks for: the outer boundary's
        /// capture and the colour each station was recorded in, outermost
        /// first.
        fn frame(&mut self) -> (BoundaryCaptureId, Vec<Color>) {
            if self.container.needs_rebuild() {
                self.container.rebuild();
            }
            if self.container.needs_layout() {
                self.container.layout();
            }
            let recording = self.container.render_recorded();
            assert_eq!(recording.boundary_slices().len(), 1);
            let colours = recording
                .primitives()
                .iter()
                .map(|primitive| {
                    let Primitive::Rect(rect) = primitive else {
                        panic!("stations record rects only")
                    };
                    rect.fill
                        .as_ref()
                        .and_then(|paint| paint.as_solid())
                        .expect("a solid fill")
                })
                .collect();
            (recording.boundary_slices()[0].capture_id, colours)
        }

        fn render_counts(&self) -> [usize; 3] {
            [0, 1, 2].map(|station| self.renders[station].load(Ordering::Relaxed))
        }

        /// Deliver one event to the inner station through all three phases
        /// and return the boundary walks it cost.
        fn dispatch_to_inner(&mut self) -> u64 {
            let path = self
                .container
                .path_for_id(self.inner)
                .expect("the inner station is indexed")
                .to_vec();
            let before = BOUNDARY_PATH_WALKS.get();
            self.container.dispatch_three_phase_at(
                &InputEvent::MouseMoved {
                    x: 2.0,
                    y: 2.0,
                    timestamp: EventTimestamp::now(),
                },
                &path,
                Some(self.inner),
            );
            BOUNDARY_PATH_WALKS.get() - before
        }
    }

    #[test]
    fn handlers_in_all_three_phases_asking_for_paint_cost_one_walk() {
        let mut rig = Rig::new(
            Answers {
                capture: true,
                ..Answers::default()
            },
            Answers {
                bubble: true,
                ..Answers::default()
            },
            Answers {
                target: true,
                ..Answers::default()
            },
        );
        let (before, _) = rig.frame();

        assert_eq!(rig.dispatch_to_inner(), 1);

        let (after, colours) = rig.frame();
        assert_ne!(after, before);
        assert_eq!(colours, [AFTER; 3], "both boundaries captured again");
    }

    #[test]
    fn capture_handlers_asking_for_paint_cost_one_walk() {
        let capture = Answers {
            capture: true,
            ..Answers::default()
        };
        let mut rig = Rig::new(capture, capture, Answers::default());
        let (before, _) = rig.frame();

        assert_eq!(rig.dispatch_to_inner(), 1);

        let (after, colours) = rig.frame();
        assert_ne!(after, before);
        assert_eq!(colours, [AFTER, AFTER, BEFORE]);
    }

    #[test]
    fn an_event_that_asks_for_nothing_walks_nothing() {
        let mut rig = Rig::new(Answers::default(), Answers::default(), Answers::default());
        let (before, _) = rig.frame();

        assert_eq!(rig.dispatch_to_inner(), 0);

        assert_eq!(rig.frame().0, before);
    }

    #[test]
    fn a_boundary_below_the_deepest_request_keeps_its_capture() {
        let mut rig = Rig::new(
            Answers::default(),
            Answers {
                bubble: true,
                ..Answers::default()
            },
            Answers::default(),
        );
        let (before, _) = rig.frame();
        let renders = rig.render_counts();

        assert_eq!(rig.dispatch_to_inner(), 1);

        let (after, colours) = rig.frame();
        assert_ne!(after, before, "the outer boundary holds the middle station");
        assert_eq!(colours, [BEFORE, AFTER, BEFORE]);
        let now = rig.render_counts();
        assert!(now[1] > renders[1]);
        assert_eq!(
            now[2], renders[2],
            "the inner boundary replays: nothing it holds asked for paint"
        );
    }

    // The outer station exchanges its children after the target asked for
    // paint, so the frozen indices no longer lead to the two boundaries.
    // Both sit under the same constraints as before and would replay.
    #[test]
    fn a_bubble_handler_that_reorders_its_children_cannot_hide_a_revoked_capture() {
        let mut rig = Rig::new(
            Answers {
                swap_children_on_bubble: true,
                ..Answers::default()
            },
            Answers::default(),
            Answers {
                target: true,
                ..Answers::default()
            },
        );
        let (before, _) = rig.frame();

        assert_eq!(rig.dispatch_to_inner(), 1);

        let (after, colours) = rig.frame();
        assert_ne!(after, before);
        assert_eq!(colours, [BEFORE, BEFORE, AFTER]);
    }

    // A handler that asks for paint and stops the dispatch ends it before
    // the bubble climbs past the request, so no later handler is left to
    // settle what is owed.
    #[test]
    fn a_target_that_asks_for_paint_and_stops_revokes_the_captures_above_it() {
        let mut rig = Rig::new(
            Answers::default(),
            Answers::default(),
            Answers {
                target: true,
                stops_propagation: true,
                ..Answers::default()
            },
        );
        let (before, _) = rig.frame();

        let walks = rig.dispatch_to_inner();

        let (after, colours) = rig.frame();
        assert_ne!(after, before);
        assert_eq!(colours, [BEFORE, BEFORE, AFTER], "both boundaries hold it");
        assert_eq!(walks, 1);
    }

    #[test]
    fn a_capture_handler_that_asks_for_paint_and_stops_revokes_the_captures_above_it() {
        let mut rig = Rig::new(
            Answers::default(),
            Answers {
                capture: true,
                stops_propagation: true,
                ..Answers::default()
            },
            Answers::default(),
        );
        let (before, _) = rig.frame();
        let renders = rig.render_counts();

        let walks = rig.dispatch_to_inner();

        let (after, colours) = rig.frame();
        assert_ne!(after, before, "the outer boundary holds the middle station");
        assert_eq!(colours, [BEFORE, AFTER, BEFORE]);
        assert_eq!(
            rig.render_counts()[2],
            renders[2],
            "the event never reached the inner station, whose boundary replays"
        );
        assert_eq!(walks, 1);
    }

    #[test]
    fn a_bubble_handler_that_asks_for_paint_and_stops_revokes_the_captures_above_it() {
        let mut rig = Rig::new(
            Answers {
                bubble: true,
                ..Answers::default()
            },
            Answers {
                bubble: true,
                stops_propagation: true,
                ..Answers::default()
            },
            Answers::default(),
        );
        let (before, _) = rig.frame();

        let walks = rig.dispatch_to_inner();

        let (after, colours) = rig.frame();
        assert_ne!(after, before, "the outer boundary holds the middle station");
        assert_eq!(
            colours,
            [BEFORE, AFTER, BEFORE],
            "the bubble ended at the middle station, below the outer one"
        );
        assert_eq!(walks, 1);
    }
}
