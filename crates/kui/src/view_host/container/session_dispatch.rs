//! Pointer-session dispatch wiring for [`ViewContainer`].
//!
//! Sessions are host-managed pointer-interaction lifetimes with an explicit
//! routing policy. While a session is active for a pointer:
//!
//! 1. **MouseMoved** routes to [`SessionHandler::on_move`] instead of
//!    walking the three-phase pipeline for an exclusive session. Cooperative
//!    sessions run after gesture recognition. The handler mutates whichever
//!    element it needs via [`SessionCtx::holder_mut`].
//! 2. **MouseButton release** matching the session's pointer ends the
//!    session and invokes [`SessionHandler::on_end`]. Cooperative sessions then merge
//!    that outcome with the normal capture pathway; exclusive sessions
//!    consume the matching release directly.
//! 3. **WindowFocusLost** ends any active session.
//!
//! Ownership requests are carried by container-local, generation-bound event
//! contexts and drained before the top-level dispatch returns.

use crate::component::{EventOutcome, EventTimestamp};
use crate::gesture::PointerId;
use crate::input::MouseButton;
use crate::interaction::{
    ElementId, HolderRef, HolderResolver, PointerSession, RequestedSession, SessionCtx,
    SessionEndReason, SessionRequestWriter, SessionRouting,
};
use crate::layout::Point;
use smallvec::SmallVec;

use super::ViewContainer;

impl HolderResolver for ViewContainer {
    fn resolve_holder(&mut self, id: ElementId) -> Option<HolderRef<'_>> {
        // The top-level dispatcher normally completes pending layout before a
        // live session runs. Keep the resolver defensive for direct teardown
        // paths: never pair a current identity path with pre-layout slots.
        if !self.live_tree_spatial_geometry_is_sound() {
            return None;
        }
        const INLINE_PATH: usize = 16;
        let path: SmallVec<[usize; INLINE_PATH]> = self.path_for_id(id)?.iter().copied().collect();
        let (elem, bounds) = self.element_at_path_mut(&path)?;
        if elem.element_id() != id {
            return None;
        }
        Some(HolderRef {
            element: elem.as_any_mut(),
            bounds,
        })
    }
}

impl ViewContainer {
    pub(super) fn begin_session_request_scope(&mut self, may_elect: bool) {
        let scope = self.session_request_sink.begin(may_elect);
        self.active_session_request_scope = Some(scope);
    }

    pub(super) fn session_request_writer(&self, may_elect: bool) -> Option<SessionRequestWriter> {
        self.active_session_request_scope
            .map(|scope| self.session_request_sink.writer(scope, may_elect))
    }

    fn take_session_requests(&self) -> Vec<RequestedSession> {
        self.active_session_request_scope
            .map_or_else(Vec::new, |scope| self.session_request_sink.take(scope))
    }

    fn close_session_request_scope(&mut self) {
        if let Some(scope) = self.active_session_request_scope.take() {
            self.session_request_sink.close(scope);
        }
    }

    /// Resolve one ownership-election generation. The last request from an
    /// election-capable context wins; terminal-context requests and all prior
    /// contenders end exactly once with `ExternalCancel`.
    fn resolve_session_requests(
        &mut self,
        requests: Vec<RequestedSession>,
        trigger_timestamp: EventTimestamp,
    ) -> Option<EventOutcome> {
        let authorized: Vec<bool> = requests
            .iter()
            .map(|request| {
                self.session_holder_is_authorized(request.requester, request.session.holder)
            })
            .collect();
        let winner_index = requests
            .iter()
            .zip(&authorized)
            .rposition(|(request, authorized)| request.may_elect && *authorized);
        let mut winner = None;
        let mut combined = None;
        for (index, (request, authorized)) in requests.into_iter().zip(authorized).enumerate() {
            let mut session = request.session;
            session.authenticate_layout_source(request.requester);
            if !authorized {
                let cursor = session.origin;
                let outcome = self.finish_unauthorized_session(
                    session,
                    request.requester,
                    SessionEndReason::ExternalCancel,
                    cursor,
                );
                combined =
                    Some(combined.map_or(outcome, |current: EventOutcome| current.or(outcome)));
                continue;
            }
            if Some(index) == winner_index {
                winner = Some(session);
                continue;
            }
            let cursor = session.origin;
            let outcome =
                self.finish_detached_session(session, SessionEndReason::ExternalCancel, cursor);
            combined = Some(combined.map_or(outcome, |current: EventOutcome| current.or(outcome)));
        }

        if let Some(session) = winner {
            let promotion_cursor = session.origin;
            if session.routing == SessionRouting::Exclusive {
                let outcome = self.cancel_active_gesture_lifecycle();
                combined = Some(combined.map_or(outcome, |current| current.or(outcome)));
                let outcome =
                    self.cancel_active_pointer_gesture(promotion_cursor, trigger_timestamp);
                combined = Some(combined.map_or(outcome, |current| current.or(outcome)));
            }
            if let Some(outcome) = (session.routing == SessionRouting::Exclusive)
                .then(|| self.release_capture_for_exclusive_session())
                .flatten()
            {
                combined = Some(combined.map_or(outcome, |current| current.or(outcome)));
            }
            if let Some(old) = self.interaction_state.end_session() {
                let outcome = self.finish_detached_session(
                    old,
                    SessionEndReason::ExternalCancel,
                    promotion_cursor,
                );
                combined = Some(combined.map_or(outcome, |current| current.or(outcome)));
            }
            // Starting the elected session is production behavior, not a
            // diagnostic. Keep the mutation outside `debug_assert!` so
            // optimized builds do not compile ownership acquisition away.
            let displaced = self.interaction_state.start_session(session);
            debug_assert!(
                displaced.is_none(),
                "the prior pointer session must be ended before election promotion",
            );
            self.request_redraw();
        }
        combined
    }

    /// A child interaction may keep durable gesture state on its owning
    /// composite ancestor (dashboard chrome is the canonical example). The
    /// private requester identity and both live paths prove that relationship;
    /// siblings, descendants, stale IDs, and unknown holders are rejected.
    fn session_holder_is_authorized(&self, requester: ElementId, holder: ElementId) -> bool {
        let (Some(requester_path), Some(holder_path)) = (
            self.id_to_path.get(&requester),
            self.id_to_path.get(&holder),
        ) else {
            return false;
        };
        requester_path.starts_with(holder_path.as_ref())
            && self.element_id_at_index_path(requester_path) == Some(requester)
            && self.element_id_at_index_path(holder_path) == Some(holder)
    }

    /// Apply a current handler's authenticated end request to the active
    /// pointer session.
    ///
    /// This deliberately reuses session election's narrow ownership rule: the
    /// requester must be the holder itself or a live descendant of it. That
    /// lets an interaction leaf terminate durable state hosted by its owning
    /// composite (the table use case), while an ancestor, sibling, stale id,
    /// or unrelated element cannot terminate a descendant's interaction.
    fn end_pointer_session_requested_by_events(
        &mut self,
        requesters: &[ElementId],
    ) -> Option<EventOutcome> {
        let holder = self.interaction_state.current_session()?.holder;
        if !requesters
            .iter()
            .copied()
            .any(|requester| self.session_holder_is_authorized(requester, holder))
        {
            return None;
        }
        self.end_active_session(SessionEndReason::HandlerRequested, None)
    }

    /// End an unauthorized request without exposing its caller-supplied holder
    /// to the live resolver. The authenticated requester remains the only
    /// layout provenance, and the invalid request can never become active.
    fn finish_unauthorized_session(
        &mut self,
        mut session: PointerSession,
        requester: ElementId,
        reason: SessionEndReason,
        cursor: Point,
    ) -> EventOutcome {
        let (invalidation, layout_target) = {
            let mut ctx = SessionCtx::new(cursor, requester);
            session.handler.on_end(&mut ctx, reason);
            (ctx.invalidation(), ctx.layout_target())
        };
        self.invalidate_boundaries_around(invalidation.needs_paint(), requester);
        self.interaction_state.invalidate_cursor();
        let outcome = EventOutcome::handled().with_invalidation(invalidation);
        let outcome = layout_target.map_or(outcome, |id| outcome.with_layout_target(id));
        let outcome = outcome.with_layout_source(requester);
        self.request_redraw();
        outcome
    }

    /// Resolve and close the current top-level request generation.
    ///
    /// Authenticated handler end requests are resolved first, preserving event
    /// order before any new ownership election. Every phase's requester is
    /// retained independently, so an unauthorized outcome cannot overwrite an
    /// authorized one during [`EventOutcome::or`] folding. Teardown callbacks
    /// emitted while resolving the election are collected in the same
    /// container-local sink. Their generation is closed before they receive
    /// `ExternalCancel`, so a retained context cannot recursively reacquire
    /// ownership from its own terminal callback.
    pub(super) fn finish_session_request_scope(
        &mut self,
        trigger_timestamp: EventTimestamp,
    ) -> Option<EventOutcome> {
        let end_requesters = self
            .active_session_request_scope
            .map_or_else(Vec::new, |scope| {
                self.session_request_sink
                    .take_pointer_session_end_requesters(scope)
            });
        let mut outcome = self.end_pointer_session_requested_by_events(&end_requesters);
        let requests = self.take_session_requests();
        if let Some(election) = self.resolve_session_requests(requests, trigger_timestamp) {
            outcome = Some(outcome.map_or(election, |current| current.or(election)));
        }
        let cleanup_requests = self
            .take_session_requests()
            .into_iter()
            .map(|request| RequestedSession {
                session: request.session,
                may_elect: false,
                requester: request.requester,
            })
            .collect();
        // Terminal callbacks above run while the originating generation is
        // still live so they may submit cleanup work through a context they
        // captured during this same dispatch. Session acquisitions are
        // transferred into the terminal-only cleanup pass; end requests are
        // deliberately discarded. Applying one here would let a losing or
        // displaced session kill the winner that was just elected.
        if let Some(scope) = self.active_session_request_scope {
            drop(
                self.session_request_sink
                    .take_pointer_session_end_requesters(scope),
            );
        }
        self.close_session_request_scope();
        if let Some(cleanup) = self.resolve_session_requests(cleanup_requests, trigger_timestamp) {
            outcome = Some(outcome.map_or(cleanup, |current| current.or(cleanup)));
        }
        if let Some(outcome) = outcome {
            self.apply_event_result(&outcome);
        }
        outcome
    }

    /// True when a pointer session is currently active.
    pub(super) fn has_active_session(&self) -> bool {
        self.interaction_state.has_session()
    }

    /// Apply rebuild-time cancellation requests after the new tree and routing
    /// census are installed. A retained holder first receives the pending
    /// layout needed to make its current identity and geometry coherent; the
    /// session is then detached before its terminal callback, making duplicate
    /// delivery structurally impossible.
    pub(super) fn cancel_pointer_sessions_requested_by_rebuild(&mut self, holders: &[ElementId]) {
        let Some(active) = self.interaction_state.current_session() else {
            return;
        };
        if !holders.contains(&active.holder) {
            return;
        }
        if let Some(outcome) = self.end_active_session(SessionEndReason::ExternalCancel, None) {
            self.apply_event_result(&outcome);
        }
    }

    /// End a session whose holder disappeared or invalidated its retained
    /// interaction during layout. This is the layout-time twin of rebuild
    /// cancellation and intentionally avoids recursively entering layout.
    pub(super) fn cancel_invalid_pointer_session_after_layout(&mut self) -> Option<EventOutcome> {
        let active = self.interaction_state.current_session()?;
        let holder = active.holder;
        #[cfg(any(test, feature = "test-introspection"))]
        let mut visits = 0_u64;
        let retains = match (self.path_for_id(holder), self.reconciler.root()) {
            (Some(path), Some(root)) => {
                let mut element = root;
                #[cfg(any(test, feature = "test-introspection"))]
                {
                    visits = 1;
                }
                let mut valid = true;
                for &index in path {
                    if element.hit_test_transparent() || element.is_semantic_boundary() {
                        valid = false;
                        break;
                    }
                    let Some(child) = element.children().get(index) else {
                        valid = false;
                        break;
                    };
                    element = child.as_ref();
                    #[cfg(any(test, feature = "test-introspection"))]
                    {
                        visits = visits
                            .checked_add(1)
                            .expect("pointer-session validation path depth exhausted");
                    }
                }
                valid
                    && element.element_id() == holder
                    && !element.hit_test_transparent()
                    && element.retains_pointer_session()
            }
            _ => false,
        };
        #[cfg(any(test, feature = "test-introspection"))]
        {
            self.session_validation_path_visits = self
                .session_validation_path_visits
                .checked_add(visits)
                .expect("pointer-session validation visit counter exhausted");
        }
        if retains {
            return None;
        }
        let session = self.interaction_state.end_session()?;
        let cursor = self
            .interaction_state
            .cursor_position()
            .unwrap_or(session.origin);
        Some(self.finish_detached_session(session, SessionEndReason::ExternalCancel, cursor))
    }

    /// Routing policy of the active session, if any.
    pub(super) fn active_session_routing(&self) -> Option<SessionRouting> {
        self.interaction_state
            .current_session()
            .map(|session| session.routing)
    }

    /// Exclusive sessions cannot share framework pointer capture. Production
    /// repairs the invariant by notifying and releasing the captured element;
    /// debug builds additionally flag the violating caller immediately.
    pub(super) fn release_capture_for_exclusive_session(&mut self) -> Option<EventOutcome> {
        let violated = self.interaction_state.captured().is_some();
        let capture_outcome = if violated {
            tracing::warn!("repairing pointer capture held alongside an exclusive PointerSession",);
            let outcome = self.release_capture_and_notify();
            self.request_redraw();
            Some(outcome)
        } else {
            None
        };
        debug_assert!(
            self.interaction_state.captured().is_none(),
            "exclusive capture repair must leave one positional owner",
        );
        capture_outcome
    }

    /// Route a [`MouseMoved`](InputEvent::MouseMoved) at `(x, y)` to the
    /// active session's handler instead of the three-phase pipeline.
    ///
    /// Returns the outcome to bubble back through the dispatch shell:
    /// always `EventOutcome::handled()` because the session handler
    /// owns the move. If the handler requested an end inside its
    /// `on_move`, the session is wound down here with
    /// [`SessionEndReason::HandlerRequested`].
    pub(super) fn route_session_move(&mut self, x: f32, y: f32) -> EventOutcome {
        let Some(mut session) = self.interaction_state.end_session() else {
            return EventOutcome::ignored();
        };

        let cursor = Point::new(x, y);
        let holder = session.holder;
        let layout_source = session.layout_source();
        let (end_requested, move_invalidation, move_target) = {
            let mut ctx = SessionCtx::new(cursor, holder).with_resolver(self);
            session.handler.on_move(&mut ctx);
            (ctx.end_requested(), ctx.invalidation(), ctx.layout_target())
        };
        self.invalidate_boundaries_around(move_invalidation.needs_paint(), holder);
        let move_outcome = move_target
            .map_or(
                EventOutcome::handled().with_invalidation(move_invalidation),
                |id| {
                    EventOutcome::handled()
                        .with_invalidation(move_invalidation)
                        .with_layout_target(id)
                },
            )
            .with_layout_source(layout_source);

        if end_requested {
            let end_outcome =
                self.finish_detached_session(session, SessionEndReason::HandlerRequested, cursor);
            // `on_move` happens before `on_end`; fold in that exact order so
            // EventOutcome's conservative layout-target semantics distinguish
            // attributed layout from irrelevant paint-only metadata.
            move_outcome.or(end_outcome)
        } else {
            self.interaction_state.start_session(session);
            move_outcome
        }
    }

    fn finish_detached_session(
        &mut self,
        mut session: PointerSession,
        reason: SessionEndReason,
        cursor: Point,
    ) -> EventOutcome {
        let holder = session.holder;
        let layout_source = session.layout_source();
        let (invalidation, layout_target) = {
            let mut ctx = SessionCtx::new(cursor, holder).with_resolver(self);
            session.handler.on_end(&mut ctx, reason);
            (ctx.invalidation(), ctx.layout_target())
        };
        self.invalidate_boundaries_around(invalidation.needs_paint(), holder);
        self.interaction_state.invalidate_cursor();
        let outcome = EventOutcome::handled().with_invalidation(invalidation);
        let outcome = layout_target.map_or(outcome, |id| outcome.with_layout_target(id));
        let outcome = outcome.with_layout_source(layout_source);
        self.request_redraw();
        outcome
    }

    /// End the active session because `reason` fired. The session is taken
    /// before invoking its callback so duplicate terminal delivery is
    /// structurally impossible.
    pub(super) fn end_active_session(
        &mut self,
        reason: SessionEndReason,
        cursor: Option<Point>,
    ) -> Option<EventOutcome> {
        self.interaction_state.current_session()?;
        self.complete_pending_layout_for_identity_geometry();
        let session = self.interaction_state.end_session()?;
        let cursor = cursor
            .or_else(|| self.interaction_state.cursor_position())
            .unwrap_or(session.origin);
        Some(self.finish_detached_session(session, reason, cursor))
    }

    /// End the active session when the released button matches its pointer.
    ///
    /// Returns the end outcome when the session ended here.
    pub(super) fn maybe_end_session_on_release(
        &mut self,
        button: MouseButton,
        cursor: Point,
    ) -> Option<EventOutcome> {
        self.maybe_end_session_on_release_with(button, SessionEndReason::PointerUp, cursor)
    }

    /// [`Self::maybe_end_session_on_release`] for a release a GESTURE
    /// handler consumed (audit C-007): the raw release routing was
    /// short-circuited, but the pointer did go up, so the session still ends with
    /// [`SessionEndReason::PointerUpClaimed`] so commit-on-release
    /// handlers clean up without double-firing the action the claiming
    /// gesture handler already performed.
    pub(super) fn maybe_end_session_on_claimed_release(
        &mut self,
        button: MouseButton,
        cursor: Point,
    ) -> Option<EventOutcome> {
        self.maybe_end_session_on_release_with(button, SessionEndReason::PointerUpClaimed, cursor)
    }

    fn maybe_end_session_on_release_with(
        &mut self,
        button: MouseButton,
        reason: SessionEndReason,
        cursor: Point,
    ) -> Option<EventOutcome> {
        let should_end = match self.interaction_state.current_session() {
            Some(session) => session.pointer == PointerId::mouse_button(button),
            None => false,
        };
        if should_end {
            self.end_active_session(reason, Some(cursor))
        } else {
            None
        }
    }

    /// End the active session because the window lost focus.
    pub(super) fn maybe_end_session_on_window_blur(&mut self) -> Option<EventOutcome> {
        let should_end = self.interaction_state.current_session().is_some();
        if should_end {
            self.end_active_session(SessionEndReason::WindowBlur, None)
        } else {
            None
        }
    }
}
