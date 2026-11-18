//! Pointer routing: mouse moves, hover transitions, cursor
//! resolution, element-tree routing, pointer signals.

use smallvec::SmallVec;

use super::super::{
    ActiveMomentumTarget, AnyElement, CursorStyle, ElementId, EventOutcome, EventTimestamp,
    FocusBehavior, FocusDomain, FocusReason, GestureSource, InputEvent, LatchedPath,
    MOMENTUM_PHASE_HANDOFF_WINDOW, MomentumHandoffCandidate, Point, PointerGestureEvent,
    PointerGestureLatch, PointerSignalEvent, Rect, ViewContainer,
};
use super::synthetic_target_ctx;
use crate::composites::RepaintBoundaryElement;
use crate::event::{PointerMomentumEvent, PointerMomentumPhase, WheelSequenceId};
use crate::interaction::{HoverPath, HoverTracker};
use crate::view_host::container::hit_test::HitTestResult;

/// Inline capacity for per-event path / dispatch scratch buffers. A
/// root-to-leaf path is bounded by tree depth; 16 covers the typical UI
/// without spilling to the heap (matching the fresh tree-query path), so the hot MouseMoved / scroll dispatches stay
/// allocation-free at steady state.
const PATH_INLINE: usize = 16;

/// Preserve a borrowed/shared hit path until identity comparison proves the
/// tracker needs to own it. `None` is the allocation-free sentinel for an
/// already-current `(id, path)` pair; a changed translated target moves its
/// shared Arc into `HoverPath` without copying.
fn prepare_hover_hit(
    tracker: &HoverTracker,
    hit: HitTestResult<'_>,
) -> (ElementId, Option<HoverPath>) {
    let already_current =
        tracker.id() == Some(hit.id) && tracker.path() == Some(hit.path.as_slice());
    let id = hit.id;
    let path = (!already_current).then(|| hit.path.into_hover_path());
    (id, path)
}

impl ViewContainer {
    /// Route to element tree and handle capture/focus requests.
    ///
    /// Uses three-phase dispatch (capture → target → bubble) for positional events.
    ///
    /// # Focus updates follow event delivery
    ///
    /// On a left-button press, focus changes are applied *after* the
    /// three-phase walk and only if the outcome did not
    /// `stops_propagation()`. An ancestor's `on_capture` returning
    /// `StopPropagation` therefore suppresses the focus shift the
    /// descendant target would otherwise have caused — matching
    /// DOM/AppKit/SwiftUI semantics where focus follows event delivery,
    /// not hit-test geometry.
    ///
    /// # Capture
    ///
    /// The outcome's `Capture(id)` request (produced by
    /// `EventOutcome::capture_current`) names the element that takes
    /// capture. The path is resolved via `path_for_id()`, which works
    /// uniformly for any indexed element id.
    pub(super) fn route_to_element_tree_with_capture(
        &mut self,
        event: &InputEvent,
    ) -> EventOutcome {
        let Some((x, y)) = event.position() else {
            // Non-positional and synthetic events use the root forwarding path.
            return self.route_to_element_tree(event);
        };
        let pos = Point::new(x, y);
        let Some(hit) = self.hit_test_interactive(pos) else {
            // A topology awaiting layout has no coherent geometry snapshot,
            // so even outside-press side effects must wait for layout.
            if !self.authoritative_spatial_geometry_is_available() {
                if matches!(event, InputEvent::MouseButton { .. })
                    && let Some(layer) = Self::overlay_layer_mut_static(&mut self.reconciler)
                {
                    // Do not leave a pre-reconcile backdrop press armed: a
                    // later authoritative release must not dismiss from a
                    // sequence whose terminal sample safely missed.
                    layer.cancel_all_barrier_presses();
                }
                return EventOutcome::ignored();
            }
            if matches!(event, InputEvent::MouseButton { pressed: true, .. }) {
                self.handle_press_with_no_hit(pos);
            }
            // Positional delivery is target-based. The root fallback is for
            // non-positional/synthetic events; forwarding a positional miss
            // would bypass current hit-test participation and transparency.
            return EventOutcome::ignored();
        };

        let path = hit.path.into_owned();
        let hit_id = hit.id;
        let is_mouse_press = matches!(event, InputEvent::MouseButton { pressed: true, .. });

        if is_mouse_press {
            self.active_scene_id = self
                .scene_id_at_position(pos)
                .or_else(|| self.scene_id_for_path(&path));
            self.scene_context_initialized = true;
            // A press that resolves to overlay *content* (not the
            // barrier) must clear any in-flight backdrop press flag —
            // otherwise a press-on-backdrop → drag-into-content →
            // click-on-backdrop sequence would leave the flag set
            // and the next backdrop release would mis-fire dismiss.
            self.cancel_modal_barrier_press_for_path(&path);
        }

        // Route event using three-phase dispatch first. Focus updates
        // run *after* the walk, gated on the outcome: if an ancestor's
        // `on_capture` returned `StopPropagation` the descendant did
        // not receive the press, so focus must not shift to it. This
        // matches DOM/AppKit/SwiftUI semantics where focus follows
        // event delivery, not hit-test geometry.
        let result = self.dispatch_three_phase_at(event, &path, Some(hit_id));

        if is_mouse_press {
            self.apply_post_walk_focus_update(&result, &path, hit_id, pos);
        }

        // If element requested a redraw (internal visual state
        // changed), honor it.
        self.apply_event_result(&result);
        self.apply_capture_request(&result, &path, hit_id);
        self.apply_release_request(&result);

        result
    }

    /// Apply the focus-shift / outside-press-blur / pending-restore-cancel
    /// decision that follows a mouse press's three-phase walk. Skipped
    /// when the walk stopped propagation — focus follows event delivery,
    /// not hit-test geometry.
    fn apply_post_walk_focus_update(
        &mut self,
        result: &EventOutcome,
        path: &[usize],
        hit_id: ElementId,
        pos: Point,
    ) {
        if result.stops_propagation() {
            return;
        }
        let focus_behavior = self
            .element_at_path_mut(path)
            .map(|(elem, _)| elem.focus_behavior())
            .unwrap_or(FocusBehavior::none());
        if focus_behavior.can_focus() {
            self.focus_main_target(hit_id, path.to_vec(), FocusReason::Pointer);
            return;
        }
        // Press on a non-focusable hit does NOT clear focus by default.
        // Matches DOM, AppKit, SwiftUI, Flutter, UIKit, WPF, GTK: focus
        // only moves when a focusable element is hit.
        //
        // Exception: the currently focused element can opt into
        // Flutter-style outside-press blur via
        // `FocusState::blur_on_outside_press()`. When that flag is set
        // and the press is outside the focused element's bounds, we
        // clear focus here.
        if self.apply_outside_press_blur(pos) {
            // Outside-press blur fired; pending-restore cancellation
            // below would be redundant because focus has already been
            // cleared.
        } else if self.pending_focus_restore.is_some() && !self.pending_focus_targets(hit_id) {
            self.pending_focus_restore = None;
        }
    }

    /// Apply the outcome's `Capture(id)` request. Looks up the
    /// captured element's path; falls back to the hit target if the id
    /// index is stale (e.g. the tree was just rebuilt). Asserts the
    /// capture target stays along the hit path.
    fn apply_capture_request(&mut self, result: &EventOutcome, path: &[usize], hit_id: ElementId) {
        let Some(capture_id) = result.capture_target() else {
            return;
        };
        if let Some(target_path) = self.path_for_id(capture_id) {
            // Capture should land along the natural hit path — either
            // an ancestor of the hit element (parent claims), the hit
            // itself (target self-capture), or a descendant on the same
            // chain. Anything else would route subsequent events
            // outside the hit chain.
            debug_assert!(
                path.starts_with(target_path) || target_path.starts_with(path),
                "Capture target {capture_id:?} is neither an ancestor nor descendant \
                 of the hit target; capture must stay along the hit path"
            );
            self.interaction_state.request_capture(capture_id);
        } else {
            // Captured element was not found in the id index — fall
            // back to the hit target so capture still resolves to a
            // live path. The dispatch loop is permissive here.
            tracing::warn!(
                target_id = capture_id.raw(),
                "Capture target not found, falling back to hit target"
            );
            self.interaction_state.request_capture(hit_id);
        }
    }

    /// Apply an unconditional release (`is_released`) or a conditional
    /// release that only fires when the captured element matches the
    /// outcome's release target.
    ///
    /// `pub(super)` so the gesture channel can apply release requests
    /// carried by gesture outcomes (audit C-007).
    pub(super) fn apply_release_request(&mut self, result: &EventOutcome) {
        if result.is_released() {
            self.interaction_state.release_capture();
        } else if let Some(release_id) = result.release_target_id()
            && self.interaction_state.captured() == Some(release_id)
        {
            self.interaction_state.release_capture();
        }
    }

    /// Handle a mouse press whose hit-test missed every interactive
    /// element. Sticky focus is preserved by default; the currently
    /// focused element can opt into Flutter-style outside-press blur via
    /// `FocusState::blur_on_outside_press()`. Either way, any pending
    /// focus-restore is cancelled — the user has clicked somewhere
    /// unrelated.
    fn handle_press_with_no_hit(&mut self, pos: Point) {
        self.active_scene_id = self.scene_id_at_position(pos);
        self.scene_context_initialized = true;
        if self.apply_outside_press_blur(pos) {
        } else if self.pending_focus_restore.is_some() {
            self.pending_focus_restore = None;
        }
    }

    pub(super) fn pending_focus_targets(&self, hit_id: ElementId) -> bool {
        self.pending_focus_restore.as_ref().is_some_and(|pending| {
            pending.target.domain == FocusDomain::Main && pending.target.element_id == hit_id
        })
    }

    /// If the currently focused element opted into Flutter-style
    /// outside-press blur via `FocusState::blur_on_outside_press()`, and
    /// the press at `pos` lies outside that element's bounds, clear focus
    /// and return `true`. Otherwise return `false` and leave focus
    /// untouched.
    ///
    /// Called from the two press-handling branches in
    /// `route_to_element_tree_with_capture` (non-focusable hit and
    /// hit-test miss). The focusable-hit branch does not need to call
    /// this — focusing the new target via `set_focus` naturally clears
    /// the old focus.
    ///
    /// Associated overlay routes can extend the focused element's owned
    /// region through `focus_region_of` (for example, an autocomplete
    /// dropdown attached to a focused field).
    pub(super) fn apply_outside_press_blur(&mut self, pos: Point) -> bool {
        let Some(focused) = self.focus_manager.focused().cloned() else {
            return false;
        };
        // The flag is read off the focused element, not the press's hit
        // target. Look it up via the recorded path — and verify identity, as
        // every sibling consumer of a cached path does (`notify_focus_change`,
        // `dispatch_command`, `build_event_path`). `focused.path` is only
        // refreshed post-layout, so in the rebuild→layout window it can point
        // at a different element; without this check the opt-in flag and the
        // bounds read on the next line could come from two different elements.
        let wants_blur = self
            .element_at_path_mut(&focused.path)
            .is_some_and(|(elem, _)| {
                elem.element_id() == focused.element_id && elem.wants_outside_press_blur()
            });
        if !wants_blur {
            return false;
        }
        let Some(bounds) = self.bounds_for_id(focused.element_id) else {
            // No bounds recorded (focused element hasn't been laid out
            // since the last `rebuild_spatial_index`). Preserve focus —
            // a stale absent entry is safer than firing a spurious blur.
            return false;
        };
        if bounds.contains(pos) {
            return false;
        }
        // Extend the owned region by any overlay route that declared
        // itself a focus region for the currently focused element.
        // Used by attached popups (autocomplete dropdowns, comboboxes)
        // whose content should not blur their owning field.
        if let Some(layer) = Self::overlay_layer_static(&self.reconciler) {
            for region in layer.focus_region_bounds_for(focused.element_id) {
                if region.contains(pos) {
                    return false;
                }
            }
        }
        self.clear_main_focus(FocusReason::OutsidePress);
        true
    }

    /// Handle MouseMoved with centralized hover tracking.
    ///
    /// This method:
    /// 1. Hit-tests to find the topmost interactive element.
    /// 2. Synthesizes `MouseLeft` / `PointerEntered` (each routed through
    ///    three-phase dispatch) if the hover target changed.
    /// 3. Routes the `MouseMoved` itself through three-phase capture →
    ///    target → bubble using the cached hover path. Ancestors observe
    ///    pointer movement in their subtree via `on_capture`, matching
    ///    the DOM/SwiftUI/iced model.
    pub(super) fn handle_mouse_moved(&mut self, x: f32, y: f32) -> EventOutcome {
        // `route_event` already recorded cursor_position and will resolve
        // the cursor after this returns; we just hit-test and dispatch.

        let passive_result = self.handle_passive_hover_moved(x, y);
        let (active_result, has_target) = self.dispatch_active_hover_transition_at(x, y);

        // Route MouseMoved through three-phase dispatch so ancestors get
        // first crack via `on_capture`. Without this, only the deepest
        // hovered descendant sees the move and parents (e.g., ScrollView)
        // can't observe pointer movement in their slots.
        let result = if has_target && self.hover.path().is_some() {
            // Copy the cached hover path into inline scratch so the immutable
            // `hover` borrow is released before the `&mut self` dispatch — at
            // typical depth this stays on the stack (no per-move heap alloc,
            // unlike the previous `to_vec()`).
            let mut path: SmallVec<[usize; PATH_INLINE]> = SmallVec::new();
            if let Some(cached) = self.hover.path() {
                path.extend_from_slice(cached);
            }
            let event = InputEvent::MouseMoved {
                x,
                y,
                timestamp: EventTimestamp::now(),
            };
            let hover_id = self.hover.id();
            self.dispatch_three_phase_at(&event, &path, hover_id)
        } else {
            EventOutcome::ignored()
        };

        // If element requested a redraw (internal visual state changed), honor it
        self.apply_event_result(&result);

        passive_result.or(active_result).or(result)
    }

    /// Update the active `hover` tracker for the cursor at `(x, y)` and
    /// dispatch any synthesized `MouseLeft` / `PointerEntered` to the old
    /// and new hover targets.
    ///
    /// Used by [`Self::handle_mouse_moved`] in the no-capture path and by
    /// the capture short-circuit in [`Self::route_event_inner`] so hover
    /// state stays in sync during press-drags. Returns the dispatched
    /// outcome and whether the cursor currently resolves to an interactive
    /// element.
    pub(super) fn dispatch_active_hover_transition_at(
        &mut self,
        x: f32,
        y: f32,
    ) -> (EventOutcome, bool) {
        let pos = Point::new(x, y);
        let new_hit = self
            .hit_test_interactive(pos)
            .map(|hit| prepare_hover_hit(&self.hover, hit));
        self.dispatch_active_hover_transition_from_hit(x, y, new_hit)
    }

    /// Apply an already-resolved interactive hit to the centralized hover
    /// tracker and dispatch the exact leave/enter transition it produces.
    ///
    /// The normal pointer path supplies a spatial-index hit; offset-only
    /// scrolling supplies a fresh tree-walk hit while that index is
    /// intentionally stale. Keeping the state transition in one helper avoids
    /// the lazy path silently overwriting identity and thereby suppressing the
    /// synthesized events on the next real mouse move.
    fn dispatch_active_hover_transition_from_hit(
        &mut self,
        x: f32,
        y: f32,
        new_hit: Option<(ElementId, Option<HoverPath>)>,
    ) -> (EventOutcome, bool) {
        let new_id = new_hit.as_ref().map(|(id, _)| *id);
        let cached_hover_id = self.hover.id();
        let target_changed = cached_hover_id != new_id;
        // Drive the shared HoverTracker; it returns the synthesized
        // MouseLeft / PointerEntered events to dispatch. Overlay content
        // participates through the same unified hit-test tree.
        let transition = if target_changed {
            self.hover.apply_hit(
                x,
                y,
                new_hit.and_then(|(id, path)| path.map(|path| (id, path))),
            )
        } else if let Some((id, Some(path))) = new_hit {
            // Identity survived but its positional path changed or was
            // missing. Refresh the cache without synthesizing leave/enter.
            self.hover.set(Some(id), Some(path));
            Default::default()
        } else {
            Default::default()
        };

        let mut outcome = EventOutcome::ignored();
        if !transition.is_empty() {
            // Mirror the change in InteractionState (kept for queries
            // outside this module) and request a redraw for visual state.
            self.interaction_state.set_hovered(new_id);
            self.request_redraw();

            if let Some(path) = transition.leave {
                // The leave path belongs to the PREVIOUS hover target;
                // verify against the pre-transition id.
                let result = self.dispatch_three_phase_at(
                    &InputEvent::MouseLeft {
                        timestamp: EventTimestamp::now(),
                    },
                    path.as_slice(),
                    cached_hover_id,
                );
                self.apply_event_result(&result);
                outcome = outcome.or(result);
            }

            if let Some(enter) = transition.enter
                && new_id.is_some()
                && let Some(path) = self.hover.cloned_path()
            {
                let result = self.dispatch_three_phase_at(
                    &InputEvent::PointerEntered {
                        x: enter.x,
                        y: enter.y,
                        timestamp: EventTimestamp::now(),
                    },
                    path.as_slice(),
                    new_id,
                );
                self.apply_event_result(&result);
                outcome = outcome.or(result);
            }

            self.interaction_state.clear_prev_hovered();
        }

        (outcome, new_id.is_some())
    }

    pub(super) fn handle_passive_hover_moved(&mut self, x: f32, y: f32) -> EventOutcome {
        let pos = Point::new(x, y);
        let new_hit = self
            .hit_test_passive_hover(pos)
            .map(|hit| prepare_hover_hit(&self.passive_hover, hit));
        self.dispatch_passive_hover_transition_from_hit(x, y, new_hit, true)
    }

    /// Apply an already-resolved passive-hover hit.
    ///
    /// Normal pointer movement delivers a stable-target move after resolving
    /// the passive R-tree. Authoritative geometry re-hits pass `false` because
    /// they refresh enter/leave state without representing new pointer input;
    /// this also prevents invalidation-triggered re-hits from re-delivering the
    /// same move.
    fn dispatch_passive_hover_transition_from_hit(
        &mut self,
        x: f32,
        y: f32,
        new_hit: Option<(ElementId, Option<HoverPath>)>,
        deliver_stable_move: bool,
    ) -> EventOutcome {
        let new_id = new_hit.as_ref().map(|(id, _)| *id);
        let cached_hover_id = self.passive_hover.id();
        let target_changed = cached_hover_id != new_id;
        let transition = if target_changed {
            self.passive_hover.apply_hit(
                x,
                y,
                new_hit.and_then(|(id, path)| path.map(|path| (id, path))),
            )
        } else if let Some((id, Some(path))) = new_hit {
            self.passive_hover.set(Some(id), Some(path));
            Default::default()
        } else {
            Default::default()
        };

        if transition.is_empty() {
            return if deliver_stable_move {
                self.dispatch_passive_hover_move(x, y, new_id)
            } else {
                EventOutcome::ignored()
            };
        }

        let dirty_registry = self.dirty_registry.clone();
        let request_writer = self.session_request_writer(true);
        let mut result = EventOutcome::ignored();
        if let Some(path) = transition.leave
            && let Some((elem, bounds)) = self.element_at_path_mut(path.as_slice())
        {
            let elem_id = elem.element_id();
            let ctx = synthetic_target_ctx(Some(elem_id), request_writer.clone());
            let event = InputEvent::MouseLeft {
                timestamp: EventTimestamp::now(),
            };
            let leave_result = { elem.on_event(&event, &ctx, bounds) };
            let invalidate_captures =
                super::route_source_invalidation(elem, &leave_result, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, path.as_slice());
            result = result.or(leave_result);
            #[cfg(any(test, feature = "test-introspection"))]
            self.record_dispatch(
                Some(elem_id),
                super::super::DispatchChannel::Event,
                super::input_event_kind(&event),
            );
        }

        if let Some(enter) = transition.enter
            && let Some(path) = self.passive_hover.cloned_path()
            && let Some((elem, bounds)) = self.element_at_path_mut(path.as_slice())
        {
            let elem_id = elem.element_id();
            let ctx = synthetic_target_ctx(Some(elem_id), request_writer.clone());
            let event = InputEvent::PointerEntered {
                x: enter.x,
                y: enter.y,
                timestamp: EventTimestamp::now(),
            };
            let enter_result = { elem.on_event(&event, &ctx, bounds) };
            let invalidate_captures =
                super::route_source_invalidation(elem, &enter_result, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, path.as_slice());
            result = result.or(enter_result);
            #[cfg(any(test, feature = "test-introspection"))]
            self.record_dispatch(
                Some(elem_id),
                super::super::DispatchChannel::Event,
                super::input_event_kind(&event),
            );
        }

        self.apply_event_result(&result);
        result
    }

    /// Deliver continuous movement once to the stable passive-hover target.
    ///
    /// This dedicated channel is independent of active target, capture, and
    /// pointer-session routing. Its invalidation-only return type prevents a
    /// passive observer from claiming ownership or affecting propagation, and
    /// direct delivery does not forward the event into the observer's child.
    fn dispatch_passive_hover_move(
        &mut self,
        x: f32,
        y: f32,
        target: Option<ElementId>,
    ) -> EventOutcome {
        let Some(target) = target else {
            return EventOutcome::ignored();
        };
        let Some(path) = self.passive_hover.cloned_path() else {
            return EventOutcome::ignored();
        };

        let dirty_registry = self.dirty_registry.clone();
        let Some((elem, bounds)) = self.element_at_path_mut(path.as_slice()) else {
            return EventOutcome::ignored();
        };
        if elem.element_id() != target {
            return EventOutcome::ignored();
        }
        let invalidation = elem.on_passive_hover_move(Point::new(x, y), bounds);
        let result = EventOutcome::ignored()
            .with_invalidation(invalidation)
            .with_layout_source(target);
        let invalidate_captures = super::route_source_invalidation(elem, &result, &dirty_registry);
        self.invalidate_event_boundaries(invalidate_captures, path.as_slice());
        #[cfg(any(test, feature = "test-introspection"))]
        self.record_dispatch(
            Some(target),
            super::super::DispatchChannel::PassiveHoverMove,
            "MouseMoved",
        );
        self.apply_event_result(&result);
        result
    }

    pub(super) fn hovered_element_mut(&mut self) -> Option<(&mut dyn AnyElement, Rect)> {
        let path = self.hover.path()?;
        let root = self.reconciler.root_mut()?;
        Self::element_at_path_mut_from_root(root, self.root_bounds, path)
    }

    // ========================================================================
    // Cursor style resolution
    // ========================================================================

    /// Resolve the cursor style for a given position.
    ///
    /// Priority order:
    /// 1. Captured element's cursor (during drag operations)
    /// 2. Hovered element's position-dependent cursor
    /// 3. Default cursor
    ///
    /// The OS-side `window.set_cursor` call is deduplicated separately in
    /// [`crate::interaction::InteractionState`]: `set_cursor` only flips
    /// the dirty flag when the requested style differs from the last
    /// applied one. That guarantees the platform call is on-demand even
    /// when this resolver is invoked every layout cycle.
    pub(super) fn resolve_cursor(&mut self, pos: Point) {
        let cursor = self.compute_cursor_for_position(pos);
        self.interaction_state.set_cursor(cursor);
        self.interaction_state
            .set_last_resolved_cursor_position(Some(pos));
    }

    /// Refresh stationary active and passive hover from the authoritative
    /// geometry snapshot. A laid-out live tree uses translated/current exact
    /// queries while its index is stale; a reconciled tree awaiting layout
    /// stays on the retained completed frame. Any target change is dispatched
    /// immediately as the same `MouseLeft` then `PointerEntered` pair a real
    /// mouse move produces.
    pub(crate) fn rehit_test_hover_at_cursor_from_authoritative_geometry(&mut self) {
        let Some(pos) = self.interaction_state.cursor_position() else {
            return;
        };
        let hit = self
            .hit_test_interactive(pos)
            .map(|hit| prepare_hover_hit(&self.hover, hit));
        let _ = self.dispatch_active_hover_transition_from_hit(pos.x, pos.y, hit);
        let passive_hit = self
            .hit_test_passive_hover(pos)
            .map(|hit| prepare_hover_hit(&self.passive_hover, hit));
        let _ = self.dispatch_passive_hover_transition_from_hit(pos.x, pos.y, passive_hit, false);
    }

    /// Re-resolve the cursor for the current pointer position after
    /// rebuild/layout changes. Keeps stationary pointers correct when the
    /// hovered element moves or its cursor policy mutates without a fresh
    /// `MouseMoved` event.
    ///
    /// Skips the walk when the cursor isn't dirty *and* the resolved position
    /// is already cached for the current pointer position. The post-layout
    /// pipeline marks the cursor dirty before calling this, so layout-driven
    /// refreshes always re-walk; per-move callers only re-walk when actually
    /// needed.
    #[inline]
    pub(crate) fn refresh_cursor_for_current_position(&mut self) {
        let Some(pos) = self.interaction_state.cursor_position() else {
            return;
        };
        let dirty = self.interaction_state.take_cursor_dirty();
        let position_changed = self.interaction_state.last_resolved_cursor_position() != Some(pos);
        if dirty || position_changed {
            self.resolve_cursor(pos);
        }
    }

    /// Compute the cursor style for a position.
    ///
    /// Queries elements in priority order (capture > hover) and returns
    /// the first non-None cursor, or Default if none found.
    pub(super) fn compute_cursor_for_position(&self, pos: Point) -> CursorStyle {
        // Priority 0: an active session with a pinned cursor wins
        // unconditionally. Resize / drag gestures use this to keep their
        // cursor regardless of which element happens to be under the
        // pointer.
        if let Some(session) = self.interaction_state.current_session()
            && let Some(lock) = session.cursor_lock
        {
            return lock;
        }

        // Priority 1: If a main-tree element has pointer capture, use its
        // cursor (drag operations keep their cursor regardless of position).
        // Resolve the path live from `path_for_id` so a rebuild that
        // shuffled the element's index can't desync the cursor.
        if let Some(captured_id) = self.interaction_state.captured()
            && let Some(path) = self.path_for_id(captured_id)
            && let Some(cursor) = self.query_cursor_along_path(path, pos)
        {
            return cursor;
        }

        // Priority 2: Overlays own the cursor when they own the pointer.
        // - A blocking overlay owns the entire window, even outside its
        //   visual bounds, so the main tree must not contribute a cursor.
        // - A non-blocking overlay (popup/tooltip) owns the cursor only
        //   while the pointer is inside its bounds; outside, fall through.
        // Priority 2: hovered element (unified — covers user view AND
        // overlay subtrees through the layer). Modal barriers report
        // `CursorStyle::Default` so backdrop hover resolves to the
        // standard cursor naturally.
        if let Some(path) = self.hover.path()
            && let Some(cursor) = self.query_cursor_along_path(path, pos)
        {
            return cursor;
        }

        CursorStyle::Default
    }

    /// Query cursor style by walking the element path from leaf to root.
    ///
    /// Returns the first non-None cursor found, allowing child elements
    /// to override parent cursors.
    pub(super) fn query_cursor_along_path(
        &self,
        path: &[usize],
        pos: Point,
    ) -> Option<CursorStyle> {
        let root = self.reconciler.root()?;
        Self::query_cursor_path_recursive(root, self.root_bounds, path, pos)
    }

    pub(super) fn query_cursor_path_recursive(
        element: &dyn AnyElement,
        bounds: Rect,
        path: &[usize],
        pos: Point,
    ) -> Option<CursorStyle> {
        if let Some((&index, remaining_path)) = path.split_first() {
            let local_child_bounds = element.cached_child_bounds().get(index).copied()?;
            let child_bounds = Rect::new(
                Point::new(
                    bounds.origin.x + local_child_bounds.origin.x,
                    bounds.origin.y + local_child_bounds.origin.y,
                ),
                local_child_bounds.size,
            );
            let child = element.children().get(index)?;
            if let Some(cursor) =
                Self::query_cursor_path_recursive(child.as_ref(), child_bounds, remaining_path, pos)
            {
                return Some(cursor);
            }
        }

        let local_pos = Point::new(pos.x - bounds.origin.x, pos.y - bounds.origin.y);
        element.cursor_style_at(local_pos, bounds)
    }

    /// Route an event to the element tree.
    pub(super) fn route_to_element_tree(&mut self, event: &InputEvent) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let request_writer = self.session_request_writer(true);
        let root_bounds = self.root_bounds;
        if let Some(root) = self.reconciler.root_mut() {
            let root_id = root.element_id();
            let ctx = synthetic_target_ctx(Some(root_id), request_writer);
            let outcome = { root.on_event(event, &ctx, root_bounds) };
            let invalidate_captures =
                super::route_source_invalidation(root, &outcome, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, &[]);
            #[cfg(any(test, feature = "test-introspection"))]
            self.record_dispatch(
                Some(root_id),
                super::super::DispatchChannel::Event,
                super::input_event_kind(event),
            );
            return outcome;
        }
        EventOutcome::ignored()
    }

    /// Route one stateless wheel/precision-scroll sample.
    ///
    /// Every sample targets the current pointer position. The spatial entry's
    /// element id is verified before delivery so a rebuild/layout window cannot
    /// redirect the sample to a different element now occupying stale indices.
    /// Stateful target latching belongs exclusively to source-tagged direct
    /// gesture routing.
    pub(super) fn route_pointer_signal(&mut self, event: &PointerSignalEvent) -> EventOutcome {
        let (x, y) = event.position();
        let pos = Point::new(x, y);
        let hit = if !self.live_tree_spatial_geometry_is_sound() {
            // Reconciliation installed a topology whose cached child bounds
            // still describe the previous layout. Retain that completed
            // spatial frame and identity-resolve its hit into the live tree.
            self.hit_test_pointer_signal_target(pos)
        } else if self.layout_changed_since_last_index_rebuild {
            // Offset-only scrolling updates cached child bounds before the
            // next frame. Phase-less wheel samples must therefore target
            // fresh geometry every tick, but need not rebuild two R-trees
            // and every routing map just to answer one point query.
            self.hit_test_pointer_signal_target_current_geometry(pos)
        } else {
            self.rebuild_spatial_index();
            self.hit_test_pointer_signal_target(pos)
        };
        let Some((id, path)) = hit else {
            return EventOutcome::ignored();
        };
        // Id-verify every delivery. A content-only rebuild can shift sibling
        // indices while leaving the old R-tree path in place; in that window
        // the entry's id is still authoritative and the refreshed id map can
        // recover its current path. A pathological NoChange mutation leaves
        // both caches stale, so identity resolution rejects the impostor and
        // this remains a safe miss.
        if self.leaf_id_at_path(&path) != Some(id) {
            let Some(verified) = self.resolve_latched_target_path(id, &path) else {
                return EventOutcome::ignored();
            };
            return self.route_pointer_signal_along_path(event, &verified);
        }
        self.route_pointer_signal_along_path(event, &path)
    }

    /// Walk the cached `path` leaf-to-root, dispatching `event` to
    /// `on_pointer_signal` on each level. First handler to return
    /// `Handled` short-circuits the walk. The descent/bubble mechanics
    /// (and the aliasing invariants they rest on) live in
    /// [`dispatch_bubble_along_path`].
    pub(super) fn route_pointer_signal_along_path(
        &mut self,
        event: &PointerSignalEvent,
        path: &[usize],
    ) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let root_bounds = self.root_bounds;
        let Some(root) = self.reconciler.root_mut() else {
            return EventOutcome::ignored();
        };

        #[cfg(any(test, feature = "test-introspection"))]
        let mut dispatched: SmallVec<[ElementId; PATH_INLINE]> = SmallVec::new();
        let outcome = dispatch_bubble_along_path(root, root_bounds, path, |elem, bounds| {
            #[cfg(any(test, feature = "test-introspection"))]
            dispatched.push(elem.element_id());
            let result = elem.on_pointer_signal(event, bounds);
            super::route_source_invalidation(elem, &result, &dirty_registry);
            result
        });

        #[cfg(any(test, feature = "test-introspection"))]
        {
            let event_kind = super::pointer_signal_kind(event);
            for id in dispatched {
                self.record_dispatch(
                    Some(id),
                    super::super::DispatchChannel::PointerSignal,
                    event_kind,
                );
            }
        }

        outcome
    }

    /// Route a stateful direct gesture with explicit source provenance.
    ///
    /// The target identity is acquired only on `Start`. Updates and terminal
    /// phases must match the current source, preventing a late phase from an
    /// older native wheel sequence from closing a newer transaction.
    pub(super) fn route_pointer_gesture_from(
        &mut self,
        source: GestureSource,
        event: &PointerGestureEvent,
    ) -> EventOutcome {
        use crate::component::PointerGesturePhase;

        match event.phase() {
            PointerGesturePhase::Start => {
                let (x, y) = event.position();
                let previous_outcome =
                    self.cancel_pointer_gesture_latch(Point::new(x, y), event.timestamp());
                // A new direct transaction supersedes every prior wheel-tail
                // handoff or active continuation.
                self.clear_wheel_continuation();
                let pos = Point::new(x, y);
                let hit = if !self.live_tree_spatial_geometry_is_sound() {
                    self.hit_test_pointer_signal_target(pos)
                } else if self.layout_changed_since_last_index_rebuild {
                    self.hit_test_pointer_signal_target_current_geometry(pos)
                } else {
                    self.rebuild_spatial_index();
                    self.hit_test_pointer_signal_target(pos)
                };
                let Some((id, path)) = hit else {
                    // No participating target; do not establish a latch.
                    return previous_outcome;
                };
                // Id-verify before latching (audit G9) — see the matching
                // check in `route_pointer_signal`. A content-only rebuild can
                // leave this R-tree path positional-stale while its id map is
                // fresh, so recover the entry element's current path when
                // possible; if both caches are stale, miss safely.
                let path = if self.leaf_id_at_path(&path) == Some(id) {
                    path.as_ref().iter().copied().collect::<LatchedPath>()
                } else {
                    let Some(verified) = self.resolve_latched_target_path(id, &path) else {
                        return previous_outcome;
                    };
                    verified
                };
                let outcome = self.route_pointer_gesture_along_path(event, &path);
                self.pointer_gesture_latch = Some(PointerGestureLatch {
                    source,
                    target_id: id,
                    path,
                });
                previous_outcome.or(outcome)
            }
            PointerGesturePhase::Update => {
                let Some(mut latch) = self.pointer_gesture_latch.take() else {
                    return EventOutcome::ignored();
                };
                if latch.source != source {
                    self.pointer_gesture_latch = Some(latch);
                    return EventOutcome::ignored();
                }
                if self.validate_latched_target_path(latch.target_id, &mut latch.path) {
                    let outcome = self.route_pointer_gesture_along_path(event, &latch.path);
                    self.pointer_gesture_latch = Some(latch);
                    outcome
                } else {
                    self.cancel_unreachable_pointer_gesture_latch(latch.target_id, event)
                }
            }
            PointerGesturePhase::End | PointerGesturePhase::Cancel => {
                let Some(mut latch) = self.pointer_gesture_latch.take() else {
                    return EventOutcome::ignored();
                };
                if latch.source != source {
                    self.pointer_gesture_latch = Some(latch);
                    return EventOutcome::ignored();
                }
                let target_is_reachable =
                    self.validate_latched_target_path(latch.target_id, &mut latch.path);
                let outcome = if target_is_reachable {
                    self.route_pointer_gesture_along_path(event, &latch.path)
                } else {
                    // The incoming event is itself terminal — deliver
                    // it via the defensive walk if the element is
                    // still alive so its gesture state closes.
                    self.dispatch_pointer_gesture_by_walk(latch.target_id, event)
                };

                match (latch.source, event.phase()) {
                    (GestureSource::Wheel(sequence_id), PointerGesturePhase::End) => {
                        if target_is_reachable {
                            self.momentum_handoff_candidate = Some(MomentumHandoffCandidate {
                                sequence_id,
                                target_id: latch.target_id,
                                path: latch.path,
                                deadline: event.timestamp().instant + MOMENTUM_PHASE_HANDOFF_WINDOW,
                            });
                        }
                    }
                    (GestureSource::Wheel(sequence_id), PointerGesturePhase::Cancel) => {
                        self.clear_wheel_sequence_continuation(sequence_id);
                    }
                    (GestureSource::Independent, _) => {}
                    (_, PointerGesturePhase::Start | PointerGesturePhase::Update) => {
                        unreachable!("terminal branch received non-terminal phase")
                    }
                }
                outcome
            }
        }
    }

    /// Deliver a terminal cancellation to the current pan/zoom target and
    /// clear its latch. A missing latch is an idempotent no-op.
    pub(in crate::view_host::container) fn cancel_active_pointer_gesture(
        &mut self,
        position: Point,
        timestamp: EventTimestamp,
    ) -> EventOutcome {
        self.cancel_pointer_gesture_latch(position, timestamp)
    }

    fn cancel_pointer_gesture_latch(
        &mut self,
        position: Point,
        timestamp: EventTimestamp,
    ) -> EventOutcome {
        let Some(mut latch) = self.pointer_gesture_latch.take() else {
            return EventOutcome::ignored();
        };
        let cancel = PointerGestureEvent::PanZoomCancel {
            x: position.x,
            y: position.y,
            timestamp,
        };
        if self.validate_latched_target_path(latch.target_id, &mut latch.path) {
            self.route_pointer_gesture_along_path(&cancel, &latch.path)
        } else {
            self.dispatch_pointer_gesture_by_walk(latch.target_id, &cancel)
        }
    }

    /// Cancel a live wheel-direct owner before a phase-less signal begins a
    /// fresh transaction. Independent gesture ownership is preserved.
    pub(in crate::view_host::container) fn cancel_wheel_pointer_gesture(
        &mut self,
        position: Point,
        timestamp: EventTimestamp,
    ) -> EventOutcome {
        if !matches!(
            self.pointer_gesture_latch
                .as_ref()
                .map(|latch| latch.source),
            Some(GestureSource::Wheel(_))
        ) {
            return EventOutcome::ignored();
        }
        self.cancel_pointer_gesture_latch(position, timestamp)
    }

    /// Drop all direct-to-tail and active-tail ownership.
    pub(in crate::view_host::container) fn clear_wheel_continuation(&mut self) {
        self.momentum_handoff_candidate = None;
        self.active_momentum_target = None;
    }

    /// Remove identity ownership whose target no longer exists in the live
    /// routing census. Positional replacements never inherit ownership.
    pub(in crate::view_host::container) fn clear_unreachable_pointer_ownership(&mut self) {
        if self
            .pointer_gesture_latch
            .as_ref()
            .is_some_and(|latch| !self.id_to_path.contains_key(&latch.target_id))
        {
            self.pointer_gesture_latch = None;
        }
        if self
            .momentum_handoff_candidate
            .as_ref()
            .is_some_and(|candidate| !self.id_to_path.contains_key(&candidate.target_id))
        {
            self.momentum_handoff_candidate = None;
        }
        if self
            .active_momentum_target
            .as_ref()
            .is_some_and(|active| !self.id_to_path.contains_key(&active.target_id))
        {
            self.active_momentum_target = None;
        }
    }

    fn clear_wheel_sequence_continuation(&mut self, sequence_id: WheelSequenceId) {
        if self
            .momentum_handoff_candidate
            .as_ref()
            .is_some_and(|candidate| candidate.sequence_id == sequence_id)
        {
            self.momentum_handoff_candidate = None;
        }
        if self
            .active_momentum_target
            .as_ref()
            .is_some_and(|active| active.sequence_id == sequence_id)
        {
            self.active_momentum_target = None;
        }
    }

    fn claim_momentum_candidate(
        &mut self,
        sequence_id: WheelSequenceId,
        timestamp: EventTimestamp,
    ) -> Option<ActiveMomentumTarget> {
        if !self
            .momentum_handoff_candidate
            .as_ref()
            .is_some_and(|candidate| candidate.sequence_id == sequence_id)
        {
            return None;
        }
        let mut candidate = self
            .momentum_handoff_candidate
            .take()
            .expect("matching candidate was checked");
        if timestamp.instant > candidate.deadline {
            return None;
        }
        if !self.validate_latched_target_path(candidate.target_id, &mut candidate.path) {
            return None;
        }
        Some(ActiveMomentumTarget {
            sequence_id,
            target_id: candidate.target_id,
            path: candidate.path,
        })
    }

    fn dispatch_momentum_to_target(
        &mut self,
        mut target: ActiveMomentumTarget,
        event: &PointerSignalEvent,
    ) -> (EventOutcome, Option<ActiveMomentumTarget>) {
        if !self.validate_latched_target_path(target.target_id, &mut target.path) {
            return (EventOutcome::ignored(), None);
        }
        let outcome = self.route_pointer_signal_along_path(event, &target.path);
        (outcome, Some(target))
    }

    /// Route an OS momentum phase strictly along the identity acquired by the
    /// matching direct wheel transaction. This path never performs a hit test.
    pub(super) fn route_momentum_phase(
        &mut self,
        sequence_id: WheelSequenceId,
        event: &PointerMomentumEvent,
    ) -> EventOutcome {
        let timestamp = event.signal.timestamp();
        match event.phase {
            PointerMomentumPhase::Start => {
                if let Some(active) = self.active_momentum_target.take() {
                    if active.sequence_id == sequence_id {
                        let (outcome, active) =
                            self.dispatch_momentum_to_target(active, &event.signal);
                        self.active_momentum_target = active;
                        return outcome;
                    }
                    self.active_momentum_target = Some(active);
                }

                let Some(candidate) = self.claim_momentum_candidate(sequence_id, timestamp) else {
                    return EventOutcome::ignored();
                };
                let (outcome, active) = self.dispatch_momentum_to_target(candidate, &event.signal);
                self.active_momentum_target = active;
                outcome
            }
            PointerMomentumPhase::Update => {
                let active = match self.active_momentum_target.take() {
                    Some(active) if active.sequence_id == sequence_id => active,
                    Some(active) => {
                        self.active_momentum_target = Some(active);
                        return EventOutcome::ignored();
                    }
                    None => {
                        let Some(candidate) = self.claim_momentum_candidate(sequence_id, timestamp)
                        else {
                            return EventOutcome::ignored();
                        };
                        candidate
                    }
                };
                let (outcome, active) = self.dispatch_momentum_to_target(active, &event.signal);
                self.active_momentum_target = active;
                outcome
            }
            PointerMomentumPhase::End | PointerMomentumPhase::Cancel => {
                let active = match self.active_momentum_target.take() {
                    Some(active) if active.sequence_id == sequence_id => active,
                    Some(active) => {
                        self.active_momentum_target = Some(active);
                        let Some(candidate) = self.claim_momentum_candidate(sequence_id, timestamp)
                        else {
                            return EventOutcome::ignored();
                        };
                        candidate
                    }
                    None => {
                        let Some(candidate) = self.claim_momentum_candidate(sequence_id, timestamp)
                        else {
                            return EventOutcome::ignored();
                        };
                        candidate
                    }
                };
                let (outcome, _) = self.dispatch_momentum_to_target(active, &event.signal);
                outcome
            }
        }
    }

    /// The latched pan/zoom target is unreachable (audit G2): drop the
    /// latch and synthesize terminal cancellation, delivered via the
    /// defensive full-tree walk when the element is still alive. Cancellation
    /// is intentionally not a normal end: scroll consumers must discard
    /// velocity instead of launching momentum.
    fn cancel_unreachable_pointer_gesture_latch(
        &mut self,
        id: ElementId,
        event: &PointerGestureEvent,
    ) -> EventOutcome {
        let (x, y) = event.position();
        let cancel = PointerGestureEvent::PanZoomCancel {
            x,
            y,
            timestamp: event.timestamp(),
        };
        self.dispatch_pointer_gesture_by_walk(id, &cancel)
    }

    /// Deliver a pointer-gesture event to the element with `id`,
    /// resolved by the defensive full-tree walk. Target-only because
    /// only the latched element's identity is authoritative.
    fn dispatch_pointer_gesture_by_walk(
        &mut self,
        id: ElementId,
        event: &PointerGestureEvent,
    ) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let Some(path) = self.walk_tree_for_element_id(id) else {
            return EventOutcome::ignored();
        };
        let Some((elem, bounds)) = self.element_at_path_mut(&path) else {
            return EventOutcome::ignored();
        };
        let result = elem.on_pointer_gesture(event, bounds);
        let invalidate_captures = super::route_source_invalidation(elem, &result, &dirty_registry);
        self.invalidate_event_boundaries(invalidate_captures, &path);
        #[cfg(any(test, feature = "test-introspection"))]
        self.record_dispatch(
            Some(id),
            super::super::DispatchChannel::PointerGesture,
            super::pointer_gesture_kind(event),
        );
        result
    }

    /// Walk the cached `path` leaf-to-root, dispatching the gesture
    /// event to `on_pointer_gesture` on each level. Same shape as
    /// [`Self::route_pointer_signal_along_path`]; the descent/bubble
    /// mechanics live in [`dispatch_bubble_along_path`].
    pub(super) fn route_pointer_gesture_along_path(
        &mut self,
        event: &PointerGestureEvent,
        path: &[usize],
    ) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let root_bounds = self.root_bounds;
        let Some(root) = self.reconciler.root_mut() else {
            return EventOutcome::ignored();
        };

        #[cfg(any(test, feature = "test-introspection"))]
        let mut dispatched: SmallVec<[ElementId; PATH_INLINE]> = SmallVec::new();
        let dispatch = |elem: &mut dyn AnyElement, bounds| {
            #[cfg(any(test, feature = "test-introspection"))]
            dispatched.push(elem.element_id());
            let result = elem.on_pointer_gesture(event, bounds);
            super::route_source_invalidation(elem, &result, &dirty_registry);
            result
        };
        let outcome = if matches!(event, PointerGestureEvent::PanZoomCancel { .. }) {
            dispatch_bubble_along_path_all(root, root_bounds, path, dispatch)
        } else {
            dispatch_bubble_along_path(root, root_bounds, path, dispatch)
        };

        #[cfg(any(test, feature = "test-introspection"))]
        {
            let event_kind = super::pointer_gesture_kind(event);
            for id in dispatched {
                self.record_dispatch(
                    Some(id),
                    super::super::DispatchChannel::PointerGesture,
                    event_kind,
                );
            }
        }

        outcome
    }
}

/// Shared descent + leaf-to-root bubble for the pointer-signal and
/// pointer-gesture channels.
///
/// Walks `path` from `root`, pre-collecting one `(element pointer,
/// absolute bounds, child count)` level per step into a scratch stack
/// (stopping early at a stale index), then dispatches leaf-to-root
/// until a level's `dispatch` returns a handled outcome. Per-event
/// cost is `O(N)` in tree depth; the pre-collected iterative shape is
/// ~3× faster than the recursive descent it replaced (10 µs → 3 µs at
/// depth 300 on M-class hardware) — the saved cost is per-level
/// function-call frames and borrow-checker book-keeping for the
/// `&mut dyn AnyElement` chain.
///
/// Extracted as a standalone, GPU-free function (audit J12) so the
/// aliasing discipline is *checkable* under Miri with a synthetic
/// element tree — see the `pointer_dispatch_aliasing` test module:
///
/// ```text
/// cargo +nightly miri test -p kui pointer_dispatch_aliasing
/// ```
///
/// # Safety
///
/// The body uses raw pointers to bypass the borrow checker's inability
/// to express "many disjoint `&mut` references along a tree path".
/// Soundness rests on three numbered invariants:
///
/// 1. **The descent creates each `&mut` transiently.** Every step
///    re-derives `&mut *current_ptr`, uses it only to locate the next
///    child, and lets it expire before the next step. The collected
///    pointers address DISJOINT nodes along one root-to-leaf path, and
///    nothing else touches the tree while the stack is alive (the
///    callers hold `&mut self` on the container for the duration).
/// 2. **The bubble visits strictly ancestor-ward.** Dispatch order is
///    leaf → root — the exact reverse of pointer-derivation order — so
///    re-deriving `&mut *elem_ptr` at each level only invalidates
///    pointers to DESCENDANTS, all of which were already dispatched
///    and are never dereferenced again (LIFO / stacked-borrows
///    discipline).
/// 3. **Handlers must not mutate ancestor structure.** A handler may
///    mutate its OWN children — their stack entries are behind it in
///    dispatch order, so invariant (2) makes that safe — but it has no
///    path to an ancestor's child vector. This is enforced by the API
///    surface: the dispatch callbacks receive `&mut self` on the
///    element only, with no container access. The `debug_assert`
///    below re-checks each level's child count (snapshotted at
///    descent) right before its dispatch as a tripwire for
///    out-of-band violations.
fn dispatch_bubble_along_path(
    root: &mut dyn AnyElement,
    root_bounds: Rect,
    path: &[usize],
    dispatch: impl FnMut(&mut dyn AnyElement, Rect) -> EventOutcome,
) -> EventOutcome {
    dispatch_bubble_along_path_with_policy(root, root_bounds, path, true, dispatch)
}

/// Cancellation is terminal cleanup for every consumer that observed any
/// sample on the latched path. Unlike ordinary bubbling, a handled child must
/// not prevent its scrollable ancestors from discarding velocity/overscroll.
fn dispatch_bubble_along_path_all(
    root: &mut dyn AnyElement,
    root_bounds: Rect,
    path: &[usize],
    dispatch: impl FnMut(&mut dyn AnyElement, Rect) -> EventOutcome,
) -> EventOutcome {
    dispatch_bubble_along_path_with_policy(root, root_bounds, path, false, dispatch)
}

fn dispatch_bubble_along_path_with_policy(
    root: &mut dyn AnyElement,
    root_bounds: Rect,
    path: &[usize],
    stop_on_handled: bool,
    mut dispatch: impl FnMut(&mut dyn AnyElement, Rect) -> EventOutcome,
) -> EventOutcome {
    // (element pointer, absolute bounds, children len at descent). Inline
    // scratch: a root-to-leaf bubble at typical depth stays on the stack, so
    // the hot scroll / gesture dispatch does not heap-allocate per event.
    let mut stack: SmallVec<[(*mut dyn AnyElement, Rect, usize); PATH_INLINE]> =
        SmallVec::with_capacity(path.len() + 1);
    let root_children_len = root.children().len();
    let root_ptr: *mut dyn AnyElement = root;
    stack.push((root_ptr, root_bounds, root_children_len));

    let mut current_ptr: *mut dyn AnyElement = root_ptr;
    let mut current_bounds = root_bounds;

    for &idx in path {
        // SAFETY: invariant (1). `current_ptr` was pushed onto `stack`
        // in the previous iteration (or is the root); no other `&mut`
        // to `*current_ptr` is live at this point, and this one expires
        // at the end of the iteration.
        let current = unsafe { &mut *current_ptr };
        let local = current.cached_child_bounds().get(idx).copied();
        let children = current.children_mut();
        let (Some(child), Some(local_bounds)) = (children.get_mut(idx), local) else {
            break;
        };
        let abs_bounds = Rect::new(
            Point::new(
                current_bounds.origin.x + local_bounds.origin.x,
                current_bounds.origin.y + local_bounds.origin.y,
            ),
            local_bounds.size,
        );
        let child_elem: &mut dyn AnyElement = child.as_mut();
        let child_children_len = child_elem.children().len();
        current_ptr = &raw mut *child_elem;
        current_bounds = abs_bounds;
        stack.push((current_ptr, current_bounds, child_children_len));
    }

    let mut outcome = EventOutcome::ignored();
    let mut invalidate_ancestors = false;
    for (depth, &(elem_ptr, bounds, children_len_at_descent)) in stack.iter().enumerate().rev() {
        // SAFETY: invariant (2). Leaf-to-root order means this fresh
        // `&mut` only invalidates already-dispatched descendant
        // pointers; invariant (3) rules out structural mutation of the
        // not-yet-dispatched ancestors.
        let elem = unsafe { &mut *elem_ptr };
        debug_assert_eq!(
            elem.children().len(),
            children_len_at_descent,
            "pointer-dispatch invariant (3) violated: element {:?} had its child \
             list mutated between descent and dispatch — only an element's OWN \
             handler may mutate its children, and only during its own dispatch",
            elem.element_id(),
        );
        let painted_below = invalidate_ancestors;
        let result = dispatch(elem, bounds);
        invalidate_ancestors |= result.invalidation.needs_paint();
        if invalidate_ancestors {
            RepaintBoundaryElement::revoke_capture_of(elem);
        }
        // A descendant's paint mark (made by `route_source_invalidation`)
        // needs the aggregate on every element above it, or the
        // aggregate-gated paint clear cannot reach it.
        if painted_below && let Some(flags) = elem.dirty_flags_mut() {
            flags.mark_descendant_needs_paint();
        }
        if stop_on_handled && result.is_handled() {
            outcome = result;
            if invalidate_ancestors {
                // Continue invalidation, not delivery, in the SAME reverse
                // order. Reading an ancestor early could invalidate raw
                // descendant pointers that still await dispatch.
                for &(ancestor, _, _) in stack[..depth].iter().rev() {
                    // SAFETY: invariant (2) as in the dispatch loop: only
                    // not-yet-visited ancestors remain, leaf to root, and a
                    // handler can mutate its own children, never ancestors.
                    let ancestor = unsafe { &mut *ancestor };
                    RepaintBoundaryElement::revoke_capture_of(ancestor);
                    if let Some(flags) = ancestor.dirty_flags_mut() {
                        flags.mark_descendant_needs_paint();
                    }
                }
            }
            break;
        }
        if !stop_on_handled {
            outcome = outcome.or(result);
        }
    }

    outcome
}

#[cfg(test)]
mod hover_hit_storage_tests {
    use super::*;
    use crate::alloc_counter::AllocSnapshot;
    use crate::view_host::container::hit_test::HitTestPath;

    #[test]
    fn deep_same_target_borrowed_hit_short_circuits_before_ownership() {
        let id = ElementId::new();
        let deep_path: Vec<usize> = (0..32).collect();
        let mut tracker = HoverTracker::new();
        tracker.set(Some(id), Some(deep_path.clone().into()));

        let before = AllocSnapshot::current_thread();
        for _ in 0..128 {
            let (resolved_id, path) = prepare_hover_hit(
                &tracker,
                HitTestResult {
                    id,
                    path: HitTestPath::Borrowed(&deep_path),
                },
            );
            assert_eq!(resolved_id, id);
            assert!(path.is_none());
        }
        let delta = AllocSnapshot::current_thread().delta_since(before);

        assert_eq!(
            delta,
            AllocSnapshot::default(),
            "a deep unchanged borrowed hit must be compared before path ownership spills",
        );
    }
}

#[cfg(test)]
mod pointer_dispatch_aliasing {
    //! Miri-runnable aliasing tests for [`dispatch_bubble_along_path`]
    //! (audit J12). Pure CPU — a synthetic element tree, no wgpu, no
    //! winit, no GPU/FFI — so the raw-pointer descent/bubble
    //! discipline documented on the function can be *verified* rather
    //! than trusted:
    //!
    //! ```text
    //! cargo +nightly miri test -p kui pointer_dispatch_aliasing
    //! ```
    //!
    //! Covers repeated stateless scroll-signal samples,
    //! handled-outcome short-circuiting, a stale-path descent stop,
    //! and a handler that mutates its OWN children mid-bubble — the
    //! legal boundary of invariant (3): its descendants' stack entries
    //! were already dispatched, and ancestors are untouched.

    use std::sync::{Arc, Mutex};

    use super::dispatch_bubble_along_path;
    use crate::component::{
        Element, ElementNode, EventHandler, EventOutcome, EventTimestamp, LayoutCtx,
        PointerSignalEvent,
    };
    use crate::input::ScrollDelta;
    use crate::interaction::ElementId;
    use crate::layout::{BoxConstraints, Rect, Size};
    use crate::render::RenderContext;

    /// What a probe's `on_pointer_signal` does when the bubble visits it.
    enum ProbeBehavior {
        /// Log the visit and pass the event up.
        Ignore,
        /// Log the visit and consume the event (short-circuits the bubble).
        Handle,
        /// Consume the event while requesting paint beneath a boundary.
        HandlePaint,
        /// Replace already-visited children and request paint while handling.
        ReplaceOwnChildrenAndPaint,
        /// Log the visit, then REPLACE its own children: drops the old
        /// `Vec` (deallocating the just-dispatched child) and installs a
        /// fresh one. Legal under invariant (3) — and exactly the case
        /// that would explode under a non-LIFO pointer scheme.
        ReplaceOwnChildren,
    }

    /// Minimal handler-bearing element. The blanket `AnyElement` impl
    /// routes `on_pointer_signal` through `as_event_handler_mut`, same
    /// as production widgets.
    struct ProbeElement {
        id: ElementId,
        behavior: ProbeBehavior,
        children: Vec<ElementNode>,
        child_bounds: Vec<Rect>,
        /// Shared visit log: `(element id, absolute bounds)` per dispatch.
        log: Arc<Mutex<Vec<(ElementId, Rect)>>>,
    }

    impl ProbeElement {
        fn leaf(behavior: ProbeBehavior, log: &Arc<Mutex<Vec<(ElementId, Rect)>>>) -> Self {
            Self {
                id: ElementId::new(),
                behavior,
                children: Vec::new(),
                child_bounds: Vec::new(),
                log: Arc::clone(log),
            }
        }

        fn parent(
            behavior: ProbeBehavior,
            child: ProbeElement,
            child_bounds: Rect,
            log: &Arc<Mutex<Vec<(ElementId, Rect)>>>,
        ) -> Self {
            Self {
                id: ElementId::new(),
                behavior,
                children: vec![ElementNode::new(child)],
                child_bounds: vec![child_bounds],
                log: Arc::clone(log),
            }
        }
    }

    impl Element for ProbeElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.min
        }

        fn render(&self, ctx: &mut RenderContext, size: Size) {
            ctx.fill_rect(
                Rect::from_xywh(0.0, 0.0, size.width, size.height),
                crate::Color::RED,
            );
        }

        fn element_id(&self) -> ElementId {
            self.id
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

        fn as_event_handler(&self) -> Option<&dyn EventHandler> {
            Some(self)
        }

        fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
            Some(self)
        }
    }

    impl EventHandler for ProbeElement {
        fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, bounds: Rect) -> EventOutcome {
            self.log.lock().unwrap().push((self.id, bounds));
            match self.behavior {
                ProbeBehavior::Ignore => EventOutcome::ignored(),
                ProbeBehavior::Handle => EventOutcome::handled(),
                ProbeBehavior::HandlePaint => EventOutcome::redraw(),
                ProbeBehavior::ReplaceOwnChildren | ProbeBehavior::ReplaceOwnChildrenAndPaint => {
                    // Mutate the OWN subtree mid-bubble. The previous
                    // children Vec — holding the element the bubble just
                    // dispatched — is dropped and reallocated here; the
                    // helper must never touch that stale pointer again.
                    self.children = vec![ElementNode::new(ProbeElement::leaf(
                        ProbeBehavior::Ignore,
                        &self.log,
                    ))];
                    self.child_bounds = vec![Rect::from_xywh(0.0, 0.0, 1.0, 1.0)];
                    if matches!(self.behavior, ProbeBehavior::ReplaceOwnChildrenAndPaint) {
                        EventOutcome::redraw()
                    } else {
                        EventOutcome::ignored()
                    }
                }
            }
        }
    }

    fn scroll_event() -> PointerSignalEvent {
        PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: 0.0, y: -12.0 },
            x: 20.0,
            y: 20.0,
            timestamp: EventTimestamp::now(),
        }
    }

    /// Dispatch `event` through the production helper with the same
    /// closure shape `route_pointer_signal_along_path` uses (handler
    /// call + paint-mark), minus the container-level introspection.
    fn dispatch(
        root: &mut ProbeElement,
        root_bounds: Rect,
        path: &[usize],
        event: &PointerSignalEvent,
    ) -> EventOutcome {
        dispatch_bubble_along_path(root, root_bounds, path, |elem, bounds| {
            let result = elem.on_pointer_signal(event, bounds);
            if result.invalidation.needs_paint()
                && let Some(dirty) = elem.dirty_flags_mut()
            {
                dirty.mark_paint();
            }
            result
        })
    }

    /// Every stateless sample bubbles leaf-to-root with absolute bounds
    /// accumulated down the descent.
    #[test]
    fn repeated_samples_bubble_leaf_to_root_with_absolute_bounds() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let leaf = ProbeElement::leaf(ProbeBehavior::Ignore, &log);
        let leaf_id = leaf.id;
        let mid = ProbeElement::parent(
            ProbeBehavior::Ignore,
            leaf,
            Rect::from_xywh(5.0, 5.0, 20.0, 20.0),
            &log,
        );
        let mid_id = mid.id;
        let mut root = ProbeElement::parent(
            ProbeBehavior::Ignore,
            mid,
            Rect::from_xywh(10.0, 10.0, 50.0, 50.0),
            &log,
        );
        let root_id = root.id;
        let root_bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

        for _ in 0..3 {
            let outcome = dispatch(&mut root, root_bounds, &[0, 0], &scroll_event());
            assert!(!outcome.is_handled(), "all probes ignore — bubble runs out");
        }

        let log = log.lock().unwrap();
        assert_eq!(log.len(), 9, "3 samples × 3 levels");
        for sample_visits in log.chunks(3) {
            // Leaf-to-root order...
            assert_eq!(sample_visits[0].0, leaf_id);
            assert_eq!(sample_visits[1].0, mid_id);
            assert_eq!(sample_visits[2].0, root_id);
            // ...with absolute bounds accumulated during the descent.
            assert_eq!(sample_visits[0].1, Rect::from_xywh(15.0, 15.0, 20.0, 20.0));
            assert_eq!(sample_visits[1].1, Rect::from_xywh(10.0, 10.0, 50.0, 50.0));
            assert_eq!(sample_visits[2].1, root_bounds);
        }
    }

    /// A handled outcome stops the bubble: ancestors above the handling
    /// element are never visited.
    #[test]
    fn handled_outcome_short_circuits_the_bubble() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let leaf = ProbeElement::leaf(ProbeBehavior::Ignore, &log);
        let leaf_id = leaf.id;
        let mid = ProbeElement::parent(
            ProbeBehavior::Handle,
            leaf,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            &log,
        );
        let mid_id = mid.id;
        let mut root = ProbeElement::parent(
            ProbeBehavior::Ignore,
            mid,
            Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
            &log,
        );
        let root_bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

        let outcome = dispatch(&mut root, root_bounds, &[0, 0], &scroll_event());

        assert!(outcome.is_handled());
        let visited: Vec<ElementId> = log.lock().unwrap().iter().map(|(id, _)| *id).collect();
        assert_eq!(
            visited,
            vec![leaf_id, mid_id],
            "root must not be visited after mid handled the event"
        );
    }

    /// Invariant (3) boundary: a mid-path handler replaces its OWN
    /// children while the bubble is in flight. The just-dispatched
    /// descendant (whose stack pointer is now dangling) must never be
    /// touched again, and the bubble continues ancestor-ward — Miri
    /// verifies no stale pointer is dereferenced or retagged.
    #[test]
    fn handler_may_mutate_its_own_children_mid_bubble() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let leaf = ProbeElement::leaf(ProbeBehavior::Ignore, &log);
        let leaf_id = leaf.id;
        let mid = ProbeElement::parent(
            ProbeBehavior::ReplaceOwnChildren,
            leaf,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            &log,
        );
        let mid_id = mid.id;
        let mut root = ProbeElement::parent(
            ProbeBehavior::Ignore,
            mid,
            Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
            &log,
        );
        let root_id = root.id;
        let root_bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

        let outcome = dispatch(&mut root, root_bounds, &[0, 0], &scroll_event());

        assert!(!outcome.is_handled());
        let visited: Vec<ElementId> = log.lock().unwrap().iter().map(|(id, _)| *id).collect();
        assert_eq!(
            visited,
            vec![leaf_id, mid_id, root_id],
            "bubble completes leaf → mid (mutates own children) → root"
        );
        // The replacement child is installed and live.
        let mid_after = &root.children()[0];
        assert_eq!(mid_after.as_ref().children().len(), 1);
        assert_ne!(
            mid_after.as_ref().children()[0].as_ref().element_id(),
            leaf_id,
            "the original leaf was dropped and replaced"
        );
    }

    fn captured_boundary_id(
        boundary: &crate::composites::RepaintBoundaryElement,
    ) -> crate::render::BoundaryCaptureId {
        let mut context = RenderContext::new();
        Element::render(boundary, &mut context, Size::new(100.0, 100.0));
        assert_eq!(context.boundary_slices().len(), 1);
        context.boundary_slices()[0].capture_id
    }

    #[test]
    fn handled_paint_busts_boundary_without_delivering_to_ancestors() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let leaf = ProbeElement::leaf(ProbeBehavior::Ignore, &log);
        let leaf_id = leaf.id;
        let mid = ProbeElement::parent(
            ProbeBehavior::HandlePaint,
            leaf,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            &log,
        );
        let mid_id = mid.id;
        let mut boundary =
            crate::composites::RepaintBoundaryElement::for_test(ElementNode::new(mid));
        let before = captured_boundary_id(&boundary);
        let event = scroll_event();
        let outcome = dispatch_bubble_along_path(
            &mut boundary,
            Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
            &[0, 0],
            |element, bounds| element.on_pointer_signal(&event, bounds),
        );
        assert!(outcome.is_handled());
        assert!(outcome.invalidation.needs_paint());
        assert_eq!(
            log.lock()
                .unwrap()
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            vec![leaf_id, mid_id]
        );
        assert_ne!(captured_boundary_id(&boundary), before);
    }

    #[test]
    fn handled_paint_after_child_replacement_never_revisits_dropped_child() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let leaf = ProbeElement::leaf(ProbeBehavior::Ignore, &log);
        let leaf_id = leaf.id;
        let mid = ProbeElement::parent(
            ProbeBehavior::ReplaceOwnChildrenAndPaint,
            leaf,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            &log,
        );
        let mid_id = mid.id;
        let mut boundary =
            crate::composites::RepaintBoundaryElement::for_test(ElementNode::new(mid));
        let before = captured_boundary_id(&boundary);
        let event = scroll_event();
        let outcome = dispatch_bubble_along_path(
            &mut boundary,
            Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
            &[0, 0],
            |element, bounds| element.on_pointer_signal(&event, bounds),
        );
        assert!(outcome.is_handled());
        assert!(outcome.invalidation.needs_paint());
        assert_eq!(
            log.lock()
                .unwrap()
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            vec![leaf_id, mid_id]
        );
        assert_ne!(
            Element::children(&boundary)[0].as_ref().children()[0]
                .as_ref()
                .element_id(),
            leaf_id
        );
        assert_ne!(captured_boundary_id(&boundary), before);
    }

    /// A stale path index stops the descent early; the bubble runs over
    /// the collected prefix only (the defensive `else break` arm).
    #[test]
    fn descent_stops_at_a_stale_index_and_bubbles_the_prefix() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let leaf = ProbeElement::leaf(ProbeBehavior::Ignore, &log);
        let mid = ProbeElement::parent(
            ProbeBehavior::Ignore,
            leaf,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            &log,
        );
        let mid_id = mid.id;
        let mut root = ProbeElement::parent(
            ProbeBehavior::Ignore,
            mid,
            Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
            &log,
        );
        let root_id = root.id;
        let root_bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

        // Index 7 does not exist under mid: stack = [root, mid].
        let outcome = dispatch(&mut root, root_bounds, &[0, 7], &scroll_event());

        assert!(!outcome.is_handled());
        let visited: Vec<ElementId> = log.lock().unwrap().iter().map(|(id, _)| *id).collect();
        assert_eq!(
            visited,
            vec![mid_id, root_id],
            "bubble covers only the successfully-descended prefix"
        );
    }
}

#[cfg(test)]
mod delivered_path_capture_revocation {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::component::{
        BuildContext, Element, EventContext, EventHandler, LayoutCtx, View, VisualModifiers,
    };
    use crate::layout::{BoxConstraints, Size};
    use crate::render::{BoundaryCaptureId, Primitive, RenderContext};
    use crate::style::Color;

    #[derive(Clone)]
    struct PaintLeaf {
        id: ElementId,
        renders: Arc<AtomicUsize>,
    }

    struct PaintElement {
        id: ElementId,
        renders: Arc<AtomicUsize>,
        colour: Color,
    }

    impl View for PaintLeaf {
        type Element = PaintElement;

        fn build(&self, _: &mut BuildContext) -> Self::Element {
            PaintElement {
                id: self.id,
                renders: self.renders.clone(),
                colour: Color::RED,
            }
        }

        fn rebuild(&self, _: &mut Self::Element, _: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for PaintElement {
        fn element_id(&self) -> ElementId {
            self.id
        }

        fn layout(&mut self, constraints: BoxConstraints, _: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::new(40.0, 40.0))
        }

        fn render(&self, ctx: &mut RenderContext, size: Size) {
            self.renders.fetch_add(1, Ordering::Relaxed);
            ctx.fill_rect(Rect::new(Point::ZERO, size), self.colour);
        }

        fn as_event_handler(&self) -> Option<&dyn EventHandler> {
            Some(self)
        }
        fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
            Some(self)
        }
    }

    impl EventHandler for PaintElement {
        fn on_pointer_gesture(&mut self, _: &PointerGestureEvent, _: Rect) -> EventOutcome {
            self.colour = Color::GREEN;
            EventOutcome::redraw()
        }

        fn on_event(&mut self, _: &InputEvent, _: &EventContext, _: Rect) -> EventOutcome {
            self.colour = Color::GREEN;
            EventOutcome::redraw()
        }
    }

    fn capture(container: &mut ViewContainer) -> (BoundaryCaptureId, Color) {
        let recording = container.render_recorded();
        assert_eq!(recording.boundary_slices().len(), 1);
        assert_eq!(recording.primitives().len(), 1);
        let Primitive::Rect(rect) = &recording.primitives()[0] else {
            panic!("paint rectangle")
        };
        (
            recording.boundary_slices()[0].capture_id,
            rect.fill
                .as_ref()
                .and_then(|paint| paint.as_solid())
                .unwrap(),
        )
    }

    fn fallback_paint_busts_capture(missing_index: bool, three_phase: bool) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let source = ElementId::new();
        let renders = Arc::new(AtomicUsize::new(0));
        let view = PaintLeaf {
            id: source,
            renders: renders.clone(),
        };
        let mut container = ViewContainer::new(
            Box::new(move || Box::new(view.clone().repaint_boundary())),
            runtime.handle().clone(),
            crate::app::wake::WakeSlot::new(),
        );
        container.resize(Size::new(80.0, 60.0));
        container.rebuild();
        container.layout();
        let before = capture(&mut container);
        assert_eq!(before.1, Color::RED);
        let renders_before = renders.load(Ordering::Relaxed);
        if missing_index {
            container.id_to_path.remove(&source);
        } else {
            // An indexed root path is valid, but resolves to the OverlayHost
            // outside the boundary instead of this leaf.
            container.id_to_path.insert(source, Arc::from([]));
        }
        let outcome = if three_phase {
            container.dispatch_three_phase_at(
                &InputEvent::MouseMoved {
                    x: 10.0,
                    y: 10.0,
                    timestamp: EventTimestamp::now(),
                },
                &[],
                Some(source),
            )
        } else {
            container.dispatch_pointer_gesture_by_walk(
                source,
                &PointerGestureEvent::PanZoomCancel {
                    x: 10.0,
                    y: 10.0,
                    timestamp: EventTimestamp::now(),
                },
            )
        };
        assert!(
            outcome.invalidation.needs_paint(),
            "fallback reached the source"
        );
        let after = capture(&mut container);
        assert_ne!(
            after.0, before.0,
            "the delivered path must bust its boundary"
        );
        assert_eq!(
            after.1,
            Color::GREEN,
            "the same frame records the new paint"
        );
        assert!(renders.load(Ordering::Relaxed) > renders_before);
    }

    #[test]
    fn pointer_fallback_paint_with_missing_index_busts_boundary() {
        fallback_paint_busts_capture(true, false);
    }

    #[test]
    fn pointer_fallback_paint_with_stale_index_busts_boundary() {
        fallback_paint_busts_capture(false, false);
    }

    #[test]
    fn three_phase_fallback_paint_with_missing_index_busts_boundary() {
        fallback_paint_busts_capture(true, true);
    }

    #[test]
    fn three_phase_fallback_paint_with_stale_index_busts_boundary() {
        fallback_paint_busts_capture(false, true);
    }
}
