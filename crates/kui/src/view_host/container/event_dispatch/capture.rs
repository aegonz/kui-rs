//! Pointer capture, hover clearing, and post-layout refresh.

use smallvec::SmallVec;

use super::super::{
    CursorStyle, ElementId, EventContext, EventOutcome, EventPhase, EventTimestamp, InputEvent,
    ViewContainer,
};
use super::synthetic_target_ctx;

impl ViewContainer {
    /// Route pointer events to the captured element.
    ///
    /// When an element has capture, all pointer events go directly to it,
    /// regardless of cursor position. The captured `ElementId` is the
    /// only source of truth: every event resolves a fresh index path
    /// from `path_for_id`, so a rebuild that shuffled the element to a
    /// new index can't desync routing. Matches DOM PointerCapture
    /// semantics — capture is held by element identity, not tree position.
    pub(super) fn route_to_captured_element(&mut self, event: &InputEvent) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let request_writer = self.session_request_writer(true);
        let Some(captured_id) = self.interaction_state.captured() else {
            return EventOutcome::ignored();
        };
        if event.is_pointer_event() && !self.complete_pending_layout_for_identity_geometry() {
            // A terminal release must still surrender host ownership even if
            // layout could not produce an authoritative frame.
            if matches!(event, InputEvent::MouseButton { pressed: false, .. }) {
                self.interaction_state.release_capture();
            }
            return EventOutcome::ignored();
        }
        let Some(capture_path) = self.path_for_id(captured_id).map(ToOwned::to_owned) else {
            self.interaction_state.release_capture();
            return EventOutcome::ignored();
        };

        // Same invariant as `route_to_element_tree_with_capture`: a press
        // routed via capture must still cancel any sibling barrier's
        // in-flight press flag if the captured element lives inside
        // overlay content. Capture can route around the spatial-index
        // hit-test path (e.g. drag handles), so the cancel has to run
        // here too.
        if matches!(event, InputEvent::MouseButton { pressed: true, .. }) {
            self.cancel_modal_barrier_press_for_path(&capture_path);
        }

        let result = if let Some((elem, bounds)) = self.element_at_path_mut(&capture_path) {
            let elem_id = elem.element_id();
            let target_ctx = EventContext::new(EventPhase::Target, captured_id)
                .with_current_opt(Some(elem_id))
                .with_session_requests(request_writer);
            let outcome = { elem.on_event(event, &target_ctx, bounds) };
            let invalidate_captures =
                super::route_source_invalidation(elem, &outcome, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, &capture_path);
            #[cfg(any(test, feature = "test-introspection"))]
            self.record_dispatch(
                Some(elem_id),
                super::super::DispatchChannel::Event,
                super::input_event_kind(event),
            );
            outcome
        } else {
            // path_for_id returned a path but the tree walk landed nowhere
            // — extremely rare, indicates id_to_path is out of sync with
            // the tree. Surrender capture.
            self.interaction_state.release_capture();
            return EventOutcome::ignored();
        };

        // If element requested a redraw (internal visual state changed), honor it
        self.apply_event_result(&result);

        // Check for explicit release requests from the element
        let should_release = if result.is_released() {
            // Unconditional release
            true
        } else if let Some(release_id) = result.release_target_id() {
            // Conditional release - only if captured ID matches
            captured_id == release_id
        } else {
            // Auto-release on mouse button release (standard behavior)
            matches!(event, InputEvent::MouseButton { pressed: false, .. })
        };

        if should_release {
            self.interaction_state.release_capture();
        }

        result
    }

    /// Cancel any in-flight backdrop press flag if `path` resolves to
    /// modal *content* (path layout: `[1, layer_child_idx, ...]` —
    /// child[0] of `OverlayHostElement` is the user view, child[1] is
    /// the layer). No-op for paths into the user view, into a non-modal
    /// overlay, or into a barrier itself.
    ///
    /// Enforces the invariant documented in
    /// `crates/kui/src/overlay/PROPAGATION.md` (the `cancel_press()`
    /// callout): a press-on-backdrop → drag-into-content release would
    /// otherwise leave `press_started = true`, so the *next* unrelated
    /// release on the barrier would mis-fire dismiss.
    pub(in crate::view_host::container) fn cancel_modal_barrier_press_for_path(
        &mut self,
        path: &[usize],
    ) {
        if path.first().copied() != Some(1) {
            return;
        }
        let Some(layer_child) = path.get(1).copied() else {
            return;
        };
        let Some(layer) = Self::overlay_layer_mut_static(&mut self.reconciler) else {
            return;
        };
        // The layer no-ops for paths that point at a barrier itself or
        // at content with no associated barrier (popups, tooltips), so a
        // misclassified path is harmless.
        let _ = layer.cancel_barrier_press_for_content_child(layer_child);
    }

    /// Tear down every window-pointer role with exact-once `MouseLeft`
    /// delivery per element identity.
    ///
    /// The same element may simultaneously own capture, active hover, and
    /// passive hover. Those are host roles, not separate widget lifecycles, so
    /// window leave/blur sends one `MouseLeft`. Blur additionally sends one
    /// `PointerCaptureLost` and releases capture; a plain window leave keeps
    /// capture alive for a drag that may re-enter.
    pub(super) fn teardown_window_pointer_targets(
        &mut self,
        release_capture: bool,
        timestamp: EventTimestamp,
    ) -> EventOutcome {
        let captured = self.interaction_state.captured();
        let active_hover = self.hover.id();
        let passive_hover = self.passive_hover.id();
        self.hover.reset();
        self.passive_hover.reset();
        self.interaction_state.clear_hover();

        let mut targets: SmallVec<[ElementId; 3]> = SmallVec::new();
        for id in [captured, active_hover, passive_hover]
            .into_iter()
            .flatten()
        {
            if !targets.contains(&id) {
                targets.push(id);
            }
        }

        let request_writer = self.session_request_writer(false);
        let mut combined = EventOutcome::ignored();
        for id in targets {
            let event = InputEvent::MouseLeft { timestamp };
            let result = self.dispatch_synthetic_pointer_event(id, &event, request_writer.clone());
            self.apply_synthetic_pointer_effects(&result);
            combined = combined.or(result);
        }

        if release_capture {
            if let Some(id) = captured {
                let event = InputEvent::PointerCaptureLost { timestamp };
                let result = self.dispatch_synthetic_pointer_event(id, &event, request_writer);
                self.apply_synthetic_pointer_effects(&result);
                combined = combined.or(result);
            }
            // Terminal window teardown wins over any capture request emitted
            // synchronously by the notifications above.
            self.interaction_state.release_capture();
        }

        combined
    }

    fn dispatch_synthetic_pointer_event(
        &mut self,
        id: ElementId,
        event: &InputEvent,
        request_writer: Option<crate::interaction::SessionRequestWriter>,
    ) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let Some(path) = self.path_for_id(id).map(ToOwned::to_owned) else {
            return EventOutcome::ignored();
        };
        let Some((elem, bounds)) = self.element_at_path_mut(&path) else {
            return EventOutcome::ignored();
        };
        if elem.element_id() != id {
            return EventOutcome::ignored();
        }
        let ctx = synthetic_target_ctx(Some(id), request_writer);
        let result = elem.on_event(event, &ctx, bounds);
        let invalidate_captures = super::route_source_invalidation(elem, &result, &dirty_registry);
        self.invalidate_event_boundaries(invalidate_captures, &path);
        #[cfg(any(test, feature = "test-introspection"))]
        self.record_dispatch(
            Some(id),
            super::super::DispatchChannel::Event,
            super::input_event_kind(event),
        );
        result
    }

    fn apply_synthetic_pointer_effects(&mut self, result: &EventOutcome) {
        if let Some(capture_id) = result.capture_target()
            && self.path_for_id(capture_id).is_some()
        {
            self.interaction_state.request_capture(capture_id);
        }
        self.apply_release_request(result);
    }

    /// Release capture and notify the element.
    pub(in crate::view_host::container) fn release_capture_and_notify(&mut self) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let request_writer = self.session_request_writer(false);
        let mut combined = EventOutcome::ignored();
        if let Some(captured_id) = self.interaction_state.captured()
            && let Some(path) = self.path_for_id(captured_id).map(ToOwned::to_owned)
        {
            // Notify hover-like state first, then signal actual capture loss.
            if let Some((elem, bounds)) = self.element_at_path_mut(&path) {
                let elem_id = elem.element_id();
                let ctx = synthetic_target_ctx(Some(elem_id), request_writer);
                let mouse_left = InputEvent::MouseLeft {
                    timestamp: EventTimestamp::now(),
                };
                let capture_lost = InputEvent::PointerCaptureLost {
                    timestamp: EventTimestamp::now(),
                };
                let mouse_left_result = elem.on_event(&mouse_left, &ctx, bounds);
                let first_invalidate_captures =
                    super::route_source_invalidation(elem, &mouse_left_result, &dirty_registry);
                let capture_lost_result = elem.on_event(&capture_lost, &ctx, bounds);
                let invalidate_captures =
                    super::route_source_invalidation(elem, &capture_lost_result, &dirty_registry)
                        || first_invalidate_captures;
                self.invalidate_event_boundaries(invalidate_captures, &path);
                #[cfg(any(test, feature = "test-introspection"))]
                {
                    self.record_dispatch(
                        Some(elem_id),
                        super::super::DispatchChannel::Event,
                        super::input_event_kind(&mouse_left),
                    );
                    self.record_dispatch(
                        Some(elem_id),
                        super::super::DispatchChannel::Event,
                        super::input_event_kind(&capture_lost),
                    );
                }
                combined = mouse_left_result.or(capture_lost_result);
            }
        }
        self.interaction_state.release_capture();
        combined
    }

    /// Clear hover state and notify the previously hovered element.
    ///
    /// Called when mouse leaves the window to ensure the hovered element
    /// receives a MouseLeft event and clears its hover state.
    pub(super) fn clear_hover_and_notify(&mut self, timestamp: EventTimestamp) -> EventOutcome {
        let request_writer = self.session_request_writer(false);
        let active_hover = self.hover.id();
        let passive_hover = self.passive_hover.id();
        self.hover.reset();
        self.passive_hover.reset();
        self.interaction_state.clear_hover();

        let mut targets: SmallVec<[ElementId; 2]> = SmallVec::new();
        for id in [active_hover, passive_hover].into_iter().flatten() {
            if !targets.contains(&id) {
                targets.push(id);
            }
        }
        let mut combined = EventOutcome::ignored();
        for id in targets {
            let event = InputEvent::MouseLeft { timestamp };
            let result = self.dispatch_synthetic_pointer_event(id, &event, request_writer.clone());
            self.apply_synthetic_pointer_effects(&result);
            combined = combined.or(result);
        }
        combined
    }

    /// Clear pointer-position-derived cursor state when the pointer leaves
    /// this window or the window loses focus.
    pub(super) fn clear_cursor_target(&mut self) {
        self.interaction_state.set_cursor_position(None);
        self.interaction_state.set_cursor(CursorStyle::Default);
    }

    pub(super) fn handle_window_pointer_entered(
        &mut self,
        timestamp: EventTimestamp,
    ) -> EventOutcome {
        // Two distinct invalidations: `request_cursor_reapply` forces the
        // host-side `set_cursor()` even when the value is unchanged (the OS
        // may have clobbered the cursor while we were unfocused — menu-bar
        // reveal zone, drag overlays, etc.). `invalidate_cursor` forces a
        // *re-walk* of the element tree because element bounds may have
        // shifted under a stationary pointer while focus was elsewhere.
        self.interaction_state.request_cursor_reapply();
        self.interaction_state.invalidate_cursor();
        self.refresh_cursor_for_current_position();
        self.clear_stale_pointer_entry(timestamp)
    }

    pub(super) fn clear_stale_pointer_entry(&mut self, timestamp: EventTimestamp) -> EventOutcome {
        // Host-level re-entry can mean "pointer tracking resumed" without a
        // reliable current coordinate. In that case, clear stale hover/cursor
        // state instead of hit-testing a fabricated position such as (0, 0).
        if !self.has_stale_cursor_target() {
            return EventOutcome::ignored();
        }

        let cleanup = self.clear_hover_and_notify(timestamp);
        self.apply_event_result(&cleanup);
        self.clear_cursor_target();
        self.request_redraw();
        EventOutcome::handled().or(cleanup)
    }

    pub(super) fn has_stale_cursor_target(&self) -> bool {
        self.interaction_state.hovered().is_some()
            || self.interaction_state.cursor_position().is_some()
            || self.interaction_state.current_cursor() != CursorStyle::Default
    }

    /// Dispatch a synthesized `MouseLeft` to a previously-hovered element
    /// resolved by **id**, used by the post-rebuild hover refresh.
    ///
    /// A `tree_changed` rebuild nulls the cached hover *paths* (keeping the
    /// ids) in `finalize_rebuild`. When the post-layout re-hit-test then
    /// finds the cursor has moved off the previously-hovered element, the
    /// old element still owes a `MouseLeft` — but the path-based leave the
    /// live `HoverTracker::apply_hit` would have emitted is gone with the
    /// nulled path. Without this notification the old element's hover state
    /// latches forever: a follow-cursor tooltip keeps `hovered == true`, so
    /// `should_show()` stays true and the overlay is re-emitted every frame
    /// while tracking nothing (the lingering date-picker card bug).
    ///
    /// The cached path is `None` here by construction, so the element is
    /// resolved through `path_for_id` against the `id_to_path` map that
    /// `finalize_rebuild` already rebuilt. If the element was removed from
    /// the tree (e.g. navigated months) the lookup misses and we no-op —
    /// `on_unmount` handles teardown and the stale overlay is dropped by
    /// declarative reconciliation.
    fn dispatch_orphaned_hover_leave(&mut self, old_hovered_id: ElementId) {
        let dirty_registry = self.dirty_registry.clone();
        let Some(path) = self.path_for_id(old_hovered_id).map(ToOwned::to_owned) else {
            return;
        };
        if let Some((elem, bounds)) = self.element_at_path_mut(&path) {
            let elem_id = elem.element_id();
            let ctx = synthetic_target_ctx(Some(elem_id), None);
            let event = InputEvent::MouseLeft {
                timestamp: EventTimestamp::now(),
            };
            let result = elem.on_event(&event, &ctx, bounds);
            let invalidate_captures =
                super::route_source_invalidation(elem, &result, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, &path);
            #[cfg(any(test, feature = "test-introspection"))]
            self.record_dispatch(
                Some(elem_id),
                super::super::DispatchChannel::Event,
                super::input_event_kind(&event),
            );
            self.apply_event_result(&result);
        }
    }

    /// Reconcile active hover to the TOPMOST HIT at the cursor after layout.
    ///
    /// Runs unconditionally post-layout and re-hit-tests at the current cursor
    /// position. When the cached R-tree is lazily stale, the query walks
    /// exact live geometry instead of materializing the index. Hover liveness
    /// is decided by the topmost hit — never by "the cached hover id still
    /// exists". This
    /// is the user's stated invariant and the fix for the scrub-button flicker
    /// / dead-button: `finalize_rebuild` no longer reconciles hover (it used to
    /// keep a stale path "live" by mere id-survival, which suppressed this
    /// re-hit-test and stranded hover on a surviving ancestor).
    ///
    /// Decision on the re-hit-test:
    /// - **Same topmost id** (incl. both `None`): refresh the cached path to the
    ///   post-layout indices, dispatch nothing (the no-op invariant — a benign
    ///   rebuild under a stationary pointer must not flicker).
    /// - **Different id**: `MouseLeft` the old (resolved by id — its cached path
    ///   may be stale), then `PointerEntered` the new.
    /// - **Miss**: `MouseLeft` the old and clear hover.
    ///
    /// This establishes hover for a stationary pointer that had nothing hovered
    /// yet (`None -> Some`, e.g. after mount / scene change / a modal closing
    /// under the pointer), switches it when the element under the pointer
    /// changes (id churn, structural body swap), and drops it only on a genuine
    /// miss. `HoverTracker` and `InteractionState.hovered` are always updated
    /// together so they cannot diverge.
    ///
    /// The work a dispatched change's reactions ask for is done by the same
    /// `layout()` call before the frame renders
    /// (`ViewContainer::settle_hover_reactions`), so the hover shows in the
    /// frame that moved the content and leaves no frame behind.
    pub(in crate::view_host::container) fn refresh_hover_path_after_layout(&mut self) {
        let dirty_registry = self.dirty_registry.clone();
        let old_id = self.hover.id();

        let cursor_pos = match self.interaction_state.cursor_position() {
            Some(pos) => pos,
            None => {
                // Pointer is outside the window. Drop any stale hover; the
                // element already received `MouseLeft` from the window-leave
                // event, so no synthesized leave is needed here.
                if old_id.is_some() {
                    self.hover.reset();
                    self.interaction_state.clear_hover();
                }
                return;
            }
        };

        let new_hit = self.hit_test_interactive(cursor_pos);
        let new_id = new_hit.as_ref().map(|h| h.id);

        if new_id == old_id {
            // Same topmost target (including both `None`): refresh the cached
            // path to the post-layout indices and dispatch nothing.
            if let Some(hit) = new_hit {
                self.hover
                    .set(Some(hit.id), Some(hit.path.into_hover_path()));
            }
            return;
        }

        // The topmost hit changed. Take owned hit data first so the immutable
        // spatial-index borrow on `self` is released before the dispatches.
        let new_owned = new_hit.map(|h| (h.id, h.path.into_hover_path()));

        // The reactions to this change are settled by the `layout()` call
        // running this refresh, before the frame renders.
        self.hover_settle.changed = true;
        self.hover_settle.dispatching = true;

        // Leave the previously hovered element. Its cached path may be stale
        // after the rebuild, so resolve it by id; a removed element no-ops.
        if let Some(old) = old_id {
            self.dispatch_orphaned_hover_leave(old);
        }

        match new_owned {
            Some((hit_id, hit_path)) => {
                self.interaction_state.set_hovered(Some(hit_id));
                self.hover.set(Some(hit_id), Some(hit_path));
                // Send PointerEntered to the new element.
                if let Some((elem, bounds)) = self.hovered_element_mut() {
                    let elem_id = elem.element_id();
                    let ctx = synthetic_target_ctx(Some(elem_id), None);
                    let result = {
                        elem.on_event(
                            &InputEvent::PointerEntered {
                                x: cursor_pos.x,
                                y: cursor_pos.y,
                                timestamp: EventTimestamp::now(),
                            },
                            &ctx,
                            bounds,
                        )
                    };
                    let invalidate_captures =
                        super::route_source_invalidation(elem, &result, &dirty_registry);
                    if invalidate_captures
                        && let Some(path) = self.hover.path()
                        && !super::revoke_and_aggregate_along(&mut self.reconciler, path)
                    {
                        self.poison_scoped_paint_clear();
                    }
                    #[cfg(any(test, feature = "test-introspection"))]
                    self.record_dispatch(
                        Some(elem_id),
                        super::super::DispatchChannel::Event,
                        "PointerEntered",
                    );
                    self.apply_event_result(&result);
                }
            }
            None => {
                self.interaction_state.set_hovered(None);
                self.hover.reset();
            }
        }
        self.hover_settle.dispatching = false;
    }

    /// Reconcile passive hover (tooltip/overlay anchors) to the topmost passive
    /// hit at the cursor after layout. Same topmost-hit invariant and structure
    /// as [`Self::refresh_hover_path_after_layout`], against passive-hover
    /// semantics. Runs unconditionally — `finalize_rebuild` no longer
    /// reconciles passive hover. A stale spatial frame uses exact live
    /// geometry; when no passive anchors exist this remains a cheap no-op.
    pub(in crate::view_host::container) fn refresh_passive_hover_path_after_layout(&mut self) {
        let dirty_registry = self.dirty_registry.clone();
        let old_id = self.passive_hover.id();

        let cursor_pos = match self.interaction_state.cursor_position() {
            Some(pos) => pos,
            None => {
                if old_id.is_some() {
                    self.passive_hover.reset();
                }
                return;
            }
        };

        let new_hit = self.hit_test_passive_hover(cursor_pos);
        let new_id = new_hit.as_ref().map(|h| h.id);

        if new_id == old_id {
            // Same topmost passive anchor (incl. both `None`): refresh the path,
            // dispatch nothing.
            if let Some(hit) = new_hit {
                self.passive_hover
                    .set(Some(hit.id), Some(hit.path.into_hover_path()));
            }
            return;
        }

        // The topmost passive anchor changed. Take owned hit data first so the
        // spatial-index borrow on `self` is released before the dispatches.
        let new_owned = new_hit.map(|h| (h.id, h.path.into_hover_path()));

        // As for active hover: the running `layout()` settles the reactions.
        self.hover_settle.changed = true;
        self.hover_settle.dispatching = true;

        // Leave the previously hovered anchor (resolved by id) before switching,
        // or its hover state latches (see `dispatch_orphaned_hover_leave`).
        if let Some(old) = old_id {
            self.dispatch_orphaned_hover_leave(old);
        }

        match new_owned {
            Some((hit_id, hit_path)) => {
                self.passive_hover.set(Some(hit_id), Some(hit_path));
                if let Some(path) = self.passive_hover.cloned_path()
                    && let Some((elem, bounds)) = self.element_at_path_mut(path.as_slice())
                {
                    let elem_id = elem.element_id();
                    let ctx = synthetic_target_ctx(Some(elem_id), None);
                    let result = {
                        elem.on_event(
                            &InputEvent::PointerEntered {
                                x: cursor_pos.x,
                                y: cursor_pos.y,
                                timestamp: EventTimestamp::now(),
                            },
                            &ctx,
                            bounds,
                        )
                    };
                    let invalidate_captures =
                        super::route_source_invalidation(elem, &result, &dirty_registry);
                    self.invalidate_event_boundaries(invalidate_captures, path.as_slice());
                    #[cfg(any(test, feature = "test-introspection"))]
                    self.record_dispatch(
                        Some(elem_id),
                        super::super::DispatchChannel::Event,
                        "PointerEntered",
                    );
                    self.apply_event_result(&result);
                }
            }
            None => {
                self.passive_hover.reset();
            }
        }
        self.hover_settle.dispatching = false;
    }

    /// Release capture if the captured element no longer exists in the
    /// post-layout tree.
    ///
    /// Capture is keyed by `ElementId` and resolved to a path on every
    /// event via `path_for_id`, so there is no separate cache to refresh
    /// — the only post-layout obligation is to drop capture when the
    /// element vanished entirely. Called after each layout pass and
    /// after every rebuild that may have torn the captured element out
    /// of the tree.
    pub(in crate::view_host::container) fn release_capture_if_missing(&mut self) {
        let Some(captured_id) = self.interaction_state.captured() else {
            return;
        };
        if self.path_for_id(captured_id).is_none() {
            self.interaction_state.release_capture();
        }
    }
}
