//! Gesture-arena resolution.

use super::super::{
    AnyElement, DragPhase, EventContext, EventOutcome, EventPhase, Gesture, GestureArena,
    InputEvent, LatchedPath, Point, PressPhase, Rect, ViewContainer,
};
use crate::frame::{Activity, ControlFlow, Lane};

/// Position at which an INITIATING gesture activates, or `None` for
/// continuation / terminal phases (audit C-011).
///
/// Only initiating gestures honor the ancestor delivery gate
/// ([`crate::component::Element::blocks_input_delivery`]):
/// `Press::Ended`/`Cancelled` and `Drag` updates/end/cancel must keep
/// flowing so an interaction whose subtree was gated MID-gesture (e.g.
/// `.disabled` flipped while pressed) can still release its state.
fn initiating_gesture_position(gesture: &Gesture) -> Option<Point> {
    match gesture {
        Gesture::Tap { position, .. } | Gesture::LongPress { position, .. } => Some(*position),
        Gesture::Press {
            phase: PressPhase::Started,
            position,
            ..
        } => Some(*position),
        Gesture::Drag {
            phase: DragPhase::Started,
            start,
            ..
        } => Some(*start),
        _ => None,
    }
}

impl ViewContainer {
    /// Create a gesture arena.
    ///
    /// Returns a fresh [`GestureArena`] with default recognizer
    /// thresholds. The arena consolidates tap / press / drag /
    /// long-press into one host-owned lifecycle per press; no per-gesture
    /// registration or session-embedded recognizer is required.
    pub(in crate::view_host::container) fn create_gesture_arena() -> GestureArena {
        GestureArena::new()
    }

    /// Process gestures from the arena and route them to elements.
    ///
    /// Returns true if a gesture was recognized and should suppress raw event routing.
    pub(super) fn process_gestures(&mut self, event: &InputEvent) -> bool {
        // Process event through gesture arena
        let gestures = self.gesture_arena.process_event(event);

        if gestures.is_empty() {
            return false;
        }

        let drag_started = gestures.iter().any(|gesture| {
            matches!(
                gesture,
                Gesture::Drag {
                    phase: DragPhase::Started,
                    ..
                }
            )
        });

        // Track gesture target on drag start
        for gesture in &gestures {
            match gesture {
                Gesture::Press {
                    phase: PressPhase::Started,
                    position,
                    ..
                } => {
                    if let Some(hit) = self.hit_test_interactive(*position) {
                        let hit_id = hit.id;
                        let path: LatchedPath = hit.path.as_slice().iter().copied().collect();
                        self.active_scene_id = self
                            .scene_id_at_position(*position)
                            .or_else(|| self.scene_id_for_path(&path));
                        self.scene_context_initialized = true;
                        // Per-press long-press threshold (audit G3):
                        // the deepest element along the latched path
                        // that configures a duration overrides the
                        // recognizer default for THIS press, so
                        // `LongPressable::duration(..)` is honored.
                        if let Some(duration) = self.long_press_duration_for_path(&path) {
                            self.gesture_arena.override_long_press_duration(duration);
                        }
                        self.gesture_target = Some((hit_id, path));
                    }
                }
                Gesture::Drag {
                    phase: DragPhase::Started,
                    start,
                    ..
                } => {
                    if let Some(hit) = self.hit_test_interactive(*start) {
                        let hit_id = hit.id;
                        let path: LatchedPath = hit.path.as_slice().iter().copied().collect();
                        self.active_scene_id = self
                            .scene_id_at_position(*start)
                            .or_else(|| self.scene_id_for_path(&path));
                        self.scene_context_initialized = true;
                        self.gesture_target = Some((hit_id, path));
                    }
                }
                _ => {}
            }
        }

        // Route gestures to target element
        let mut handled = false;
        for gesture in gestures {
            let result = self.route_gesture(&gesture);
            if result.is_handled() {
                self.apply_event_result(&result);
                self.apply_gesture_capture_outcome(&result);
                handled = true;
            }

            // Clear gesture target on drag end/cancel
            if let Gesture::Drag { phase, .. } = &gesture
                && matches!(phase, DragPhase::Ended | DragPhase::Cancelled)
            {
                self.gesture_target = None;
            }
            if let Gesture::Press { phase, .. } = &gesture
                && (matches!(phase, PressPhase::Ended)
                    || matches!(phase, PressPhase::Cancelled) && !drag_started)
            {
                self.gesture_target = None;
            }
        }

        // Keep the wall-clock long-press deadline timer in lock-step
        // with the arena's press lifecycle (audit G3): armed while a
        // pending long-press exists, dropped on release / cancel /
        // slop-poisoning.
        self.sync_long_press_deadline_timer();
        if self.long_press_deadline_armed.is_some() {
            self.long_press_source_timestamp = Some(event.timestamp());
        }

        handled
    }

    /// Cancel the host-owned press/drag lifecycle and deliver its terminal
    /// gestures to the latched element before clearing identity state.
    ///
    /// Window teardown and exclusive ownership transfer use this path instead
    /// of dropping arena state. Cancellation contexts are terminal: any
    /// session request they emit is queued as non-electing cleanup work.
    pub(in crate::view_host::container) fn cancel_active_gesture_lifecycle(
        &mut self,
    ) -> EventOutcome {
        let cancels = self.gesture_arena.cancel_active_press();
        // Cancellation also clears cross-press tap history and diagnostic
        // pointer tracking at the ownership boundary.
        self.gesture_arena.reset();
        let mut combined = EventOutcome::ignored();
        for cancel in &cancels {
            let result = self.route_gesture_with_session_election(cancel, false);
            self.apply_gesture_capture_outcome(&result);
            combined = combined.or(result);
        }
        self.gesture_target = None;
        self.sync_long_press_deadline_timer();
        combined
    }

    /// Deepest configured [`Element::long_press_duration`] along an
    /// index path (leaf-most wins), read at press start to apply the
    /// per-press recognizer override (audit G3). Same root-descent
    /// shape as `scene_id_for_path`.
    fn long_press_duration_for_path(&self, path: &[usize]) -> Option<std::time::Duration> {
        let mut current = self.reconciler.root()?;
        let mut duration = current.long_press_duration();
        for &idx in path {
            current = current.children().get(idx)?.as_ref();
            if let Some(d) = current.long_press_duration() {
                duration = Some(d);
            }
        }
        duration
    }

    /// Reconcile the wall-clock long-press deadline timer with the
    /// arena's current deadline (audit G3, the scrollbar idle-fade
    /// deadline pattern). When a press with a pending long-press is
    /// active, a deadline registration fires at the deadline; the
    /// woken frame's rebuild runs [`Self::pump_long_press_deadline`], which
    /// fires the gesture without any input event arriving. Dropping
    /// the [`FrameRegistration`](crate::scheduler::FrameRegistration)
    /// cancels it, so release / cancel / slop-poisoning disarm for free.
    pub(in crate::view_host::container) fn sync_long_press_deadline_timer(&mut self) {
        let deadline = self.gesture_arena.long_press_deadline();
        if deadline == self.long_press_deadline_armed {
            return;
        }
        self.long_press_deadline_armed = deadline;
        if deadline.is_none() {
            self.long_press_source_timestamp = None;
        }
        self.long_press_timer = deadline.map(|deadline| {
            // A Rebuild-lane deadline registration. Its firing is the frame's
            // demand, and that frame's rebuild runs
            // `pump_long_press_deadline`.
            let registration =
                self.scheduler
                    .on_frame(Lane::Rebuild, Activity::Essential, None, |_| {
                        ControlFlow::Break
                    });
            registration.resume_at(deadline);
            registration
        });
    }

    /// Fire the active press's long-press if its deadline has passed —
    /// the rebuild-time half of the deadline mechanism (audit G3). The
    /// arena re-checks slop at fire time and emits through
    /// [`Self::route_gesture`], the same dispatch every move-driven
    /// gesture takes.
    pub(in crate::view_host::container) fn pump_long_press_deadline(&mut self) {
        let now = self.animation_time;
        let source_timestamp = self.long_press_source_timestamp;
        let gestures = self.gesture_arena.fire_due_long_press(now);
        if gestures.is_empty() {
            return;
        }
        self.begin_session_request_scope(true);
        // Deadline-fired gestures dispatch outside the input entry
        // points, so they need their own scoped-clear poison (audit I2):
        // handlers can set paint flags with no ancestor aggregate.
        self.poison_scoped_paint_clear();
        for gesture in gestures {
            let result = self.route_gesture(&gesture);
            if result.is_handled() {
                self.apply_event_result(&result);
                self.apply_gesture_capture_outcome(&result);
            }
        }
        let source_timestamp = source_timestamp
            .expect("a deadline-fired long press must retain its source input timestamp");
        let _ = self.finish_session_request_scope(source_timestamp);
        // The deadline is consumed (fired or poisoned): drop the timer.
        self.sync_long_press_deadline_timer();
    }

    /// Apply a capture / release request carried by a GESTURE outcome
    /// (audit C-007).
    ///
    /// The raw pointer path applies these post-walk in
    /// `route_to_element_tree_with_capture`; gesture outcomes never
    /// reached that path, so `EventOutcome::capture_current` returned
    /// from an `on_gesture` handler (Pressable's `Press::Started` arm)
    /// was dead config and `EventOutcome::release` from `Press::Ended`
    /// / `Cancelled` was equally inert. Unlike the raw path there is no
    /// hit path to assert the target against — the id must simply
    /// resolve; an unresolvable id is dropped (warn) rather than
    /// latched, because capture routes every subsequent pointer event
    /// and must never point at a dead element.
    fn apply_gesture_capture_outcome(&mut self, result: &EventOutcome) {
        if let Some(capture_id) = result.capture_target() {
            if self.path_for_id(capture_id).is_some() {
                self.interaction_state.request_capture(capture_id);
            } else {
                tracing::warn!(
                    target_id = capture_id.raw(),
                    "Gesture capture target not found; dropping capture request"
                );
            }
        }
        self.apply_release_request(result);
    }

    /// Route a gesture to the appropriate element.
    ///
    /// Tap gestures are dispatched to the hit-test target first and then
    /// **bubbled up** the element path when the leaf returns
    /// [`EventOutcome::is_ignored`]. This matches Flutter / SwiftUI and
    /// closes a class of "passive leaf swallows the gesture" bugs:
    /// `RectView::filled(...).on_tap(...)` used to silently drop clicks
    /// because the bare `RectElement` participates in hit testing but
    /// has no gesture handler, leaving the wrapping `Clickable` element
    /// out of the routing path. Bubbling lets the wrapper's
    /// `on_gesture` run when the leaf passes.
    ///
    /// Press-start and long-press bubble the same way when the leaf
    /// ignores them (audit C-010): the canonical `.on_press_change(..)`
    /// / `.on_long_press(..)` shapes wrap an interactive leaf
    /// (`RectView::new().on_press_change(..)`), so the latch resolves
    /// to the leaf and without the bubble the wrapper never receives
    /// the gesture — the public modifier is dead config. Press
    /// continuation (`Ended`/`Cancelled`) bubbles too so the wrapper
    /// that claimed `Started` sees its release; drags stay
    /// latch-exclusive (stateful, owned, no useful bubble semantics
    /// for "drag landed on a non-handler").
    ///
    /// The latch is held by element IDENTITY, not tree position
    /// (audit G2): the cached index path is re-verified against the
    /// latched id on every dispatch via
    /// [`Self::resolve_latched_target_path`], so a rebuild that shifts
    /// sibling indices mid-gesture re-routes to the element's new
    /// location instead of delivering to whatever now occupies the old
    /// indices. An unreachable target cancels the interaction (see
    /// [`Self::cancel_unreachable_gesture_target`]).
    ///
    /// # Ancestor delivery gate (audit C-011)
    ///
    /// Before delivering an INITIATING gesture, the resolved path is
    /// walked root → leaf against
    /// [`crate::component::Element::blocks_input_delivery`]. A gating
    /// wrapper (`.disabled`, `.hidden`, `.allows_hit_testing(false)`,
    /// `.content_shape` outside its shape) blocks delivery into its
    /// subtree — the leaf and every handler under the gate are skipped
    /// — and the bubble resumes ABOVE the outermost gate, so handlers
    /// outside the gated subtree keep their normal chance (SwiftUI
    /// parity: a tap handler attached OUTSIDE `.disabled` still fires).
    ///
    /// # Unconsumed double-tap degradation (audit C-012)
    ///
    /// `TapSequence` REPLACES the second rapid click with
    /// `Tap { count: 2 }`. When nothing on the path consumes the
    /// double, this entry point re-routes it as `Tap { count: 1 }` so
    /// the second click of a rapid burst on a plain `.on_tap` target
    /// still activates (DOM/SwiftUI/Flutter fire every click); a
    /// consumed double (an `.on_double_tap` handler ran) is not
    /// re-dispatched.
    pub(in crate::view_host::container) fn route_gesture(
        &mut self,
        gesture: &Gesture,
    ) -> EventOutcome {
        self.route_gesture_with_session_election(gesture, true)
    }

    fn route_gesture_with_session_election(
        &mut self,
        gesture: &Gesture,
        may_elect_session: bool,
    ) -> EventOutcome {
        let outcome = self.route_gesture_once(gesture, may_elect_session);
        if outcome.is_ignored()
            && let Gesture::Tap {
                button,
                modifiers,
                position,
                count: 2,
            } = gesture
        {
            return self.route_gesture_once(
                &Gesture::Tap {
                    button: *button,
                    modifiers: *modifiers,
                    position: *position,
                    count: 1,
                },
                may_elect_session,
            );
        }
        outcome
    }

    /// One routing pass: resolve the target path, apply the ancestor
    /// delivery gate, deliver to the leaf, then bubble when enabled.
    /// See [`Self::route_gesture`] for the full contract.
    fn route_gesture_once(&mut self, gesture: &Gesture, may_elect_session: bool) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let request_writer = self.session_request_writer(may_elect_session);
        // Get target based on gesture type
        let (path, target_id, allow_bubble): (LatchedPath, _, _) = match gesture {
            Gesture::Tap { position, .. } => {
                // Tap goes to element under tap position, then bubbles
                // up the path when the leaf doesn't handle it.
                if let Some(hit) = self.hit_test_interactive(*position) {
                    (hit.path.as_slice().iter().copied().collect(), hit.id, true)
                } else {
                    return EventOutcome::ignored();
                }
            }
            Gesture::Press {
                phase: PressPhase::Started,
                position,
                ..
            } => {
                if let Some((id, cached)) = self.gesture_target.clone() {
                    match self.resolve_latched_target_path(id, &cached) {
                        Some(path) => (path, id, true),
                        None => return self.cancel_unreachable_gesture_target(id),
                    }
                } else if let Some(hit) = self.hit_test_interactive(*position) {
                    (hit.path.as_slice().iter().copied().collect(), hit.id, true)
                } else {
                    return EventOutcome::ignored();
                }
            }
            Gesture::Press { .. } | Gesture::Drag { .. } | Gesture::LongPress { .. } => {
                // Latched-target dispatch, re-resolved by id per event.
                // LongPress bubbles (audit G3) and Press bubbles (audit
                // C-010) — see the method docs; drags stay
                // latch-exclusive.
                if let Some((id, cached)) = self.gesture_target.clone() {
                    let bubble =
                        matches!(gesture, Gesture::LongPress { .. } | Gesture::Press { .. });
                    match self.resolve_latched_target_path(id, &cached) {
                        Some(path) => (path, id, bubble),
                        None => return self.cancel_unreachable_gesture_target(id),
                    }
                } else {
                    return EventOutcome::ignored();
                }
            }
        };

        // Ancestor delivery gate (audit C-011): an initiating gesture
        // whose path crosses a gating wrapper never reaches the gated
        // subtree; the bubble resumes above the OUTERMOST gate.
        // Continuation/terminal phases pass (`initiating_gesture_position`
        // returns None) so mid-gesture gating still cleans up.
        if let Some(position) = initiating_gesture_position(gesture)
            && let Some(gate_depth) = self.input_delivery_gate_depth(&path, position)
        {
            if !allow_bubble {
                return EventOutcome::ignored();
            }
            return self.bubble_gesture_along_path(
                gesture,
                target_id,
                path[..gate_depth].iter().copied().collect(),
                may_elect_session,
            );
        }

        // Route gesture to leaf element first. If it returns ignored
        // and bubbling is enabled for this gesture, walk the path
        // upward toward the root and try each ancestor in turn.
        let outcome = if let Some((elem, bounds)) = self.element_at_path_mut(&path) {
            let elem_id = elem.element_id();
            let gesture_ctx = EventContext::new(EventPhase::Target, target_id)
                .with_current_opt(Some(elem_id))
                .with_session_requests(request_writer);
            let result = { elem.on_gesture(gesture, &gesture_ctx, bounds) };
            let invalidate_captures =
                super::route_source_invalidation(elem, &result, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, &path);
            #[cfg(any(test, feature = "test-introspection"))]
            self.record_dispatch(
                Some(elem_id),
                super::super::DispatchChannel::Gesture,
                super::gesture_kind(gesture),
            );
            result
        } else {
            return EventOutcome::ignored();
        };

        if !allow_bubble || !outcome.is_ignored() {
            return outcome;
        }

        self.bubble_gesture_along_path(gesture, target_id, path, may_elect_session)
    }

    /// Leaf-to-root gesture bubble over the prefixes of `current_path`:
    /// the first delivery lands at `current_path.len() - 1`, the last at
    /// the root. The gated entry point passes a TRUNCATED path so the
    /// bubble resumes above the outermost gating wrapper (audit C-011).
    fn bubble_gesture_along_path(
        &mut self,
        gesture: &Gesture,
        target_id: crate::interaction::ElementId,
        mut current_path: LatchedPath,
        may_elect_session: bool,
    ) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let request_writer = self.session_request_writer(may_elect_session);
        while !current_path.is_empty() {
            current_path.pop();
            if let Some((elem, bounds)) = self.element_at_path_mut(&current_path) {
                let elem_id = elem.element_id();
                let bubble_ctx = EventContext::new(EventPhase::Bubble, target_id)
                    .with_current_opt(Some(elem_id))
                    .with_session_requests(request_writer.clone());
                let bubbled = { elem.on_gesture(gesture, &bubble_ctx, bounds) };
                let invalidate_captures =
                    super::route_source_invalidation(elem, &bubbled, &dirty_registry);
                self.invalidate_event_boundaries(invalidate_captures, &current_path);
                #[cfg(any(test, feature = "test-introspection"))]
                self.record_dispatch(
                    Some(elem_id),
                    super::super::DispatchChannel::Gesture,
                    super::gesture_kind(gesture),
                );
                if !bubbled.is_ignored() {
                    return bubbled;
                }
            }
        }
        EventOutcome::ignored()
    }

    /// Depth (path-prefix length; `0` = root) of the OUTERMOST element
    /// along `path` whose
    /// [`blocks_input_delivery`](crate::component::Element::blocks_input_delivery)
    /// gate blocks a gesture at window-space `position`, or `None` when
    /// the path is ungated (audit C-011). Bounds accumulate down the
    /// walk so position-aware gates (`.content_shape`) test the
    /// gesture position in their own local space.
    fn input_delivery_gate_depth(&self, path: &[usize], position: Point) -> Option<usize> {
        let mut current: &dyn AnyElement = self.reconciler.root()?;
        let mut bounds = self.root_bounds;
        for depth in 0..=path.len() {
            let local = Point::new(position.x - bounds.origin.x, position.y - bounds.origin.y);
            if current.blocks_input_delivery(local, bounds.size) {
                return Some(depth);
            }
            if depth == path.len() {
                break;
            }
            let idx = path[depth];
            let local_child = current
                .cached_child_bounds()
                .get(idx)
                .copied()
                .unwrap_or(Rect::ZERO);
            bounds = Rect::new(
                Point::new(
                    bounds.origin.x + local_child.origin.x,
                    bounds.origin.y + local_child.origin.y,
                ),
                local_child.size,
            );
            current = current.children().get(idx)?.as_ref();
        }
        None
    }

    /// The latched gesture target is unreachable: not answerable by
    /// the id index and no longer the leaf of its cached path
    /// (unmounted, or displaced by a container that mutated without
    /// reporting any change). Cancelling is the only safe move —
    /// positional delivery would hand the rest of the gesture to an
    /// impostor (audit G2).
    ///
    /// Drops the latch and drives the arena's cancel transition (the
    /// same state change the `MouseLeft` pathway in `handle_mouse_left`
    /// applies) so the in-flight press lifecycle ends and the next
    /// press is not swallowed by the stale one. The cancel gestures
    /// the arena emits (`Press`/`Drag` `Cancelled` — exactly what
    /// `Pressable`-style widgets expect for releasing pressed state)
    /// are delivered to the element via the defensive full-tree walk
    /// when it is still alive. A walk miss delivers nothing: the
    /// element is gone and `on_unmount` owns its teardown.
    fn cancel_unreachable_gesture_target(
        &mut self,
        id: crate::interaction::ElementId,
    ) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let request_writer = self.session_request_writer(false);
        self.gesture_target = None;
        let cancels = self.gesture_arena.cancel_active_press();
        let Some(path) = self.walk_tree_for_element_id(id) else {
            return EventOutcome::ignored();
        };
        let mut outcome = EventOutcome::ignored();
        for cancel in &cancels {
            let Some((elem, bounds)) = self.element_at_path_mut(&path) else {
                break;
            };
            if elem.element_id() != id {
                break;
            }
            let ctx = EventContext::new(EventPhase::Target, id)
                .with_current_opt(Some(id))
                .with_session_requests(request_writer.clone());
            let result = { elem.on_gesture(cancel, &ctx, bounds) };
            let invalidate_captures =
                super::route_source_invalidation(elem, &result, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, &path);
            #[cfg(any(test, feature = "test-introspection"))]
            self.record_dispatch(
                Some(id),
                super::super::DispatchChannel::Gesture,
                super::gesture_kind(cancel),
            );
            outcome = outcome.or(result);
        }
        outcome
    }
}
