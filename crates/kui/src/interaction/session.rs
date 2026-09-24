//! Pointer sessions: host-managed gesture lifetime primitive.
//!
//! A [`PointerSession`] is the framework's answer to "this widget owns
//! pointer interaction state right now, until the interaction ends."
//! Every session declares whether that ownership is
//! [`Exclusive`](SessionRouting::Exclusive) (the sole positional router)
//! or [`Cooperative`](SessionRouting::Cooperative) (gesture recognition and
//! element capture continue to cooperate with session cleanup).
//!
//! # Why
//!
//! Element-local gesture state (`scrollbar_drag`, `selection_anchor`,
//! …) dies on `Element::on_unmount`. Reconciliation can replace an
//! element on any rebuild that lands a different child shape at the
//! same slot, even if the user is mid-drag. Hosting the interaction outside
//! the element keeps that lifetime independent from reconciliation.
//!
//! Sessions live on [`InteractionState`](super::InteractionState), not
//! on the element. The element is free to mount, unmount, rebuild, or
//! relocate — the session and its payload are unaffected. A matching
//! pointer-up, window blur, handler request, or host cancellation ends it.
//!
//! # Industry inspiration
//!
//! - DOM `setPointerCapture(pointerId)` — capture is per-pointer-id and
//!   keyed to a target node, not a tree position. Detaching the node
//!   fires `lostpointercapture` synthetically.
//! - SwiftUI `Gesture` / `@GestureState` — gesture state lives on the
//!   recognizer, decoupled from view identity.
//! - Jetpack Compose `pointerInput(key) { … }` — the drag handler runs
//!   in a coroutine that outlives recompositions.
//!
//! KUI's `PointerSession` draws on those lifetime and identity guarantees while
//! making its relationship to gesture recognition and capture explicit.

use std::any::Any;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use crate::gesture::PointerId;
use crate::input::CursorStyle;
use crate::layout::{Point, Rect};
use parking_lot::Mutex;

use super::ElementId;

/// One container-owned ownership-election generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionRequestScope {
    generation: u64,
    may_elect: bool,
    owner_thread: std::thread::ThreadId,
}

/// A session submitted during a live container dispatch generation.
pub(crate) struct RequestedSession {
    pub(crate) session: PointerSession,
    pub(crate) may_elect: bool,
    /// Element identity bound privately by the host when it created the
    /// receiving `EventContext`. Unlike `EventContext::current_id`, callers
    /// cannot rewrite this provenance before submitting a session.
    pub(crate) requester: ElementId,
}

struct SessionRequestState {
    next_generation: u64,
    active_generation: Option<u64>,
    requests: Vec<RequestedSession>,
    pointer_session_end_requesters: Vec<ElementId>,
}

/// Per-container session request transport.
///
/// The sink is owned by one `ViewContainer`; writers carry the exact active
/// generation. A copied context used after that generation closes, on another
/// thread, or after its container is dropped cannot enqueue ownership.
#[derive(Clone)]
pub(crate) struct SessionRequestSink {
    state: Arc<Mutex<SessionRequestState>>,
}

impl std::fmt::Debug for SessionRequestSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRequestSink").finish_non_exhaustive()
    }
}

impl Default for SessionRequestSink {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionRequestSink {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(SessionRequestState {
                next_generation: 0,
                active_generation: None,
                requests: Vec::new(),
                pointer_session_end_requesters: Vec::new(),
            })),
        }
    }

    pub(crate) fn begin(&self, may_elect: bool) -> SessionRequestScope {
        let mut state = self.state.lock();
        assert!(
            state.active_generation.is_none(),
            "nested top-level event dispatch cannot share a session request generation",
        );
        assert!(
            state.requests.is_empty(),
            "the prior session request generation was not drained",
        );
        assert!(
            state.pointer_session_end_requesters.is_empty(),
            "the prior pointer-session end generation was not drained",
        );
        state.next_generation = state.next_generation.wrapping_add(1).max(1);
        let generation = state.next_generation;
        state.active_generation = Some(generation);
        SessionRequestScope {
            generation,
            may_elect,
            owner_thread: std::thread::current().id(),
        }
    }

    pub(crate) fn writer(
        &self,
        scope: SessionRequestScope,
        may_elect: bool,
    ) -> SessionRequestWriter {
        SessionRequestWriter {
            state: Arc::downgrade(&self.state),
            generation: scope.generation,
            may_elect: scope.may_elect && may_elect,
            owner_thread: scope.owner_thread,
            requester: None,
        }
    }

    pub(crate) fn take(&self, scope: SessionRequestScope) -> Vec<RequestedSession> {
        let mut state = self.state.lock();
        if state.active_generation != Some(scope.generation) {
            return Vec::new();
        }
        std::mem::take(&mut state.requests)
    }

    pub(crate) fn take_pointer_session_end_requesters(
        &self,
        scope: SessionRequestScope,
    ) -> Vec<ElementId> {
        let mut state = self.state.lock();
        if state.active_generation != Some(scope.generation) {
            return Vec::new();
        }
        std::mem::take(&mut state.pointer_session_end_requesters)
    }

    pub(crate) fn close(&self, scope: SessionRequestScope) {
        let mut state = self.state.lock();
        if state.active_generation == Some(scope.generation) {
            debug_assert!(state.requests.is_empty());
            debug_assert!(state.pointer_session_end_requesters.is_empty());
            state.active_generation = None;
        }
    }
}

/// Generation-bound writer carried privately by host-created event contexts.
#[derive(Clone)]
pub(crate) struct SessionRequestWriter {
    state: Weak<Mutex<SessionRequestState>>,
    generation: u64,
    may_elect: bool,
    owner_thread: std::thread::ThreadId,
    requester: Option<ElementId>,
}

impl std::fmt::Debug for SessionRequestWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRequestWriter")
            .field("generation", &self.generation)
            .field("may_elect", &self.may_elect)
            .finish_non_exhaustive()
    }
}

impl SessionRequestWriter {
    /// Bind this transport to the element the host is about to invoke.
    ///
    /// The binding lives in the private writer rather than the public
    /// `EventContext::current_id`, so a retained/cloned context cannot forge
    /// another element as the provenance for scoped layout work.
    pub(crate) fn bind_to(mut self, requester: ElementId) -> Self {
        self.requester = Some(requester);
        self
    }

    pub(crate) fn request(&self, session: PointerSession) -> bool {
        if std::thread::current().id() != self.owner_thread {
            return false;
        }
        let Some(requester) = self.requester else {
            return false;
        };
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        let mut state = state.lock();
        if state.active_generation != Some(self.generation) {
            return false;
        }
        state.requests.push(RequestedSession {
            session,
            may_elect: self.may_elect,
            requester,
        });
        true
    }

    /// Submit an authenticated pointer-session end request while this writer's
    /// private container/generation/requester binding is still live.
    pub(crate) fn request_pointer_session_end(&self) -> bool {
        if std::thread::current().id() != self.owner_thread {
            return false;
        }
        let Some(requester) = self.requester else {
            return false;
        };
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        let mut state = state.lock();
        if state.active_generation != Some(self.generation) {
            return false;
        }
        state.pointer_session_end_requesters.push(requester);
        true
    }
}

/// Explicit per-instance session-request scope for isolated handler tests.
///
/// Production ownership always flows through a [`ViewContainer`](crate::view_host::ViewContainer).
/// Tests that intentionally call an element handler without mounting it can
/// opt into the same generation-bound request transport with this harness.
/// There is no ambient queue: callers must pass the returned
/// [`EventContext`](crate::component::EventContext) to the handler and drain
/// this exact harness instance afterward.
#[cfg(any(test, feature = "testing"))]
#[derive(Debug)]
pub struct SessionRequestTestHarness {
    sink: SessionRequestSink,
    scope: Option<SessionRequestScope>,
}

#[cfg(any(test, feature = "testing"))]
impl SessionRequestTestHarness {
    /// Open an ownership-election generation for a direct press fixture.
    #[must_use]
    pub fn election() -> Self {
        let sink = SessionRequestSink::new();
        let scope = sink.begin(true);
        Self {
            sink,
            scope: Some(scope),
        }
    }

    /// Build an event context bound to this harness's live generation.
    ///
    /// The context becomes stale as soon as [`Self::drain`] closes the
    /// generation. `current_id` is explicit so capture/target/bubble fixtures
    /// preserve the same identity contract as host dispatch.
    #[must_use]
    pub fn context(
        &self,
        phase: crate::component::EventPhase,
        target_id: ElementId,
        current_id: Option<ElementId>,
    ) -> crate::component::EventContext {
        let scope = self.scope.expect("session request harness already drained");
        crate::component::EventContext::new(phase, target_id)
            .with_current_opt(current_id)
            .with_session_requests(Some(self.sink.writer(scope, true)))
    }

    /// Drain all requests from this harness and permanently close its
    /// generation. A second drain is a test bug and panics. The fixture must
    /// drive every returned session to a terminal `on_end`; draining transfers
    /// that lifecycle responsibility to the caller.
    #[must_use]
    pub fn drain(&mut self) -> Vec<PointerSession> {
        let scope = self
            .scope
            .take()
            .expect("session request harness already drained");
        let requests = self.sink.take(scope);
        let _end_requesters = self.sink.take_pointer_session_end_requesters(scope);
        self.sink.close(scope);
        requests
            .into_iter()
            .map(|request| request.session)
            .collect()
    }
}

#[cfg(any(test, feature = "testing"))]
impl Drop for SessionRequestTestHarness {
    fn drop(&mut self) {
        if let Some(scope) = self.scope.take() {
            let abandoned = self.sink.take(scope);
            let abandoned_ends = self.sink.take_pointer_session_end_requesters(scope);
            self.sink.close(scope);
            assert!(
                (abandoned.is_empty() && abandoned_ends.is_empty()) || std::thread::panicking(),
                "SessionRequestTestHarness dropped with {} undrained session request(s) and {} end request(s)",
                abandoned.len(),
                abandoned_ends.len(),
            );
        }
    }
}

/// Unique identifier for a [`PointerSession`].
///
/// Allocated when a session starts; never reused within a process.
/// Useful for telemetry and for matching diagnostic events to a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(u64);

impl SessionId {
    /// Allocate a new unique session id.
    #[inline]
    pub fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        Self(COUNTER.fetch_add(1, Ordering::Relaxed))
    }

    /// Get the raw id value (for diagnostics only).
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

/// Why a session ended.
///
/// Passed to [`SessionHandler::on_end`] so the handler can distinguish
/// "user finished naturally" from "system canceled."
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEndReason {
    /// Pointer-up matching the session's pointer.
    PointerUp,
    /// Pointer-up matching the session's pointer, where a GESTURE
    /// handler consumed the release (audit C-007) — e.g. the bubbled
    /// Tap was handled by an ancestor `Clickable`
    /// (`Checkbox::with_label` wraps the session-starting box in one)
    /// or by the session holder itself (kui-table's sortable header).
    ///
    /// The pointer did go up, so the session ends here like
    /// `PointerUp` — but the claiming gesture handler owns the
    /// activation. Handlers that COMMIT an action on release (toggle,
    /// click) must treat this as cleanup-only, or the one click fires
    /// the action twice (once from the Tap handler, once from the
    /// session commit). Handlers whose `on_end` is pure cleanup can
    /// remain reason-blind.
    PointerUpClaimed,
    /// Window lost focus.
    WindowBlur,
    /// A session handler requested termination from
    /// [`SessionHandler::on_move`], or an ordinary event handler returned
    /// [`EventOutcome::end_pointer_session_current`](crate::component::EventOutcome::end_pointer_session_current).
    HandlerRequested,
    /// The host displaced or canceled the session during ownership transfer
    /// or teardown.
    ExternalCancel,
}

/// Borrowed element + absolute bounds returned by [`HolderResolver`].
///
/// Bridges the type-erased `&mut dyn Any` from the host-side downcast
/// (the dispatcher cannot name `AnyElement` from inside the
/// `interaction` module) with the concrete bounds the handler also
/// needs for its math.
pub struct HolderRef<'a> {
    /// Type-erased mutable element. Handlers downcast to their concrete
    /// element type via [`Any::downcast_mut`].
    pub element: &'a mut dyn Any,
    /// Absolute bounds of the element in window coordinates.
    pub bounds: Rect,
}

/// Host-side hook for resolving a session's holder back to a live
/// mutable element + bounds.
///
/// Implemented by the dispatcher on its container so handlers can pull
/// a typed borrow of the holder via [`SessionCtx::holder_mut`]. The
/// trait method ties the returned `HolderRef` lifetime to the borrow
/// of `self`, which avoids the higher-ranked lifetime problems that a
/// closure-based hook would run into.
pub trait HolderResolver {
    /// Resolve `id` to its live element + absolute bounds, or `None`
    /// if the holder has vanished from the tree.
    fn resolve_holder(&mut self, id: ElementId) -> Option<HolderRef<'_>>;
}

/// Context handed to a [`SessionHandler`] during dispatch.
///
/// Carries the current pointer position, the holder id, and an
/// optional host-side resolver so handlers can borrow the holder
/// element typed. Exposes an `end_requested` flag the handler flips to
/// ask the dispatcher to wind the session down, plus an invalidation
/// channel mirroring the per-event `EventOutcome::with_invalidation`
/// path so per-move work (hit-test refresh, redraw) survives the
/// session bypass.
pub struct SessionCtx<'a> {
    cursor: Point,
    holder: ElementId,
    resolver: Option<&'a mut dyn HolderResolver>,
    end_requested: bool,
    invalidation: crate::component::EventInvalidation,
    layout_target: Option<ElementId>,
}

impl<'a> SessionCtx<'a> {
    /// Construct a new context. Public so widget tests can drive a
    /// handler in isolation without spinning up a container.
    #[inline]
    pub fn new(cursor: Point, holder: ElementId) -> Self {
        Self {
            cursor,
            holder,
            resolver: None,
            end_requested: false,
            invalidation: crate::component::EventInvalidation::NONE,
            layout_target: None,
        }
    }

    /// Construct a context with a host-side holder resolver. Used by
    /// the dispatcher.
    #[inline]
    pub fn with_resolver(mut self, resolver: &'a mut dyn HolderResolver) -> Self {
        self.resolver = Some(resolver);
        self
    }

    /// The current pointer position in window coordinates.
    #[inline]
    pub fn cursor(&self) -> Point {
        self.cursor
    }

    /// The id of the element that started the session.
    ///
    /// The element with this id may have been replaced or removed since
    /// the session started; [`Self::holder_mut`] resolves it live.
    #[inline]
    pub fn holder_id(&self) -> ElementId {
        self.holder
    }

    /// Borrow the holder element as a concrete type, plus its absolute
    /// bounds. Returns `None` if no resolver is wired or the holder has
    /// vanished.
    pub fn holder_mut<E: Any>(&mut self) -> Option<(&mut E, Rect)> {
        let holder = self.holder;
        let resolver = self.resolver.as_deref_mut()?;
        let HolderRef { element, bounds } = resolver.resolve_holder(holder)?;
        let downcast = element.downcast_mut::<E>()?;
        Some((downcast, bounds))
    }

    /// Ask the dispatcher to end the session after this handler call
    /// returns. The dispatcher invokes
    /// [`SessionHandler::on_end`] with
    /// [`SessionEndReason::HandlerRequested`] before dropping the session.
    #[inline]
    pub fn request_end(&mut self) {
        self.end_requested = true;
    }

    /// True if the handler asked the dispatcher to end the session.
    #[inline]
    pub fn end_requested(&self) -> bool {
        self.end_requested
    }

    /// Record an invalidation request — same flags as the per-event
    /// `EventOutcome::with_invalidation` path. The dispatcher applies
    /// the accumulated flags after the handler returns.
    #[inline]
    pub fn invalidate(&mut self, flags: crate::component::EventInvalidation) {
        self.invalidation = self.invalidation.union(flags);
    }

    /// Accumulated invalidation flags. Used by the dispatcher.
    #[inline]
    pub fn invalidation(&self) -> crate::component::EventInvalidation {
        self.invalidation
    }

    /// Propose `id` as the incremental target for accumulated layout work.
    ///
    /// The host accepts the target only when retained layout topology proves
    /// that it is this session's holder or one of the holder's ancestors.
    /// Unknown, stale, descendant, or unrelated ids fall back to full layout.
    #[inline]
    pub fn invalidate_layout_target(&mut self, id: ElementId) {
        self.layout_target = Some(id);
    }

    /// Layout target requested by the handler, if any.
    #[inline]
    pub fn layout_target(&self) -> Option<ElementId> {
        self.layout_target
    }
}

/// Behavior contract for a host-driven gesture.
///
/// Implementations are stored as `Box<dyn SessionHandler>` inside
/// [`PointerSession`], which means they must be `Send + 'static`. This
/// matches KUI's requirement that view and element traits are
/// `Send + 'static`.
///
/// # Lifecycle
///
/// 1. A widget requests the session through its [`crate::component::EventContext`].
/// 2. While the session is active, the dispatcher routes pointer-move
///    events through [`SessionHandler::on_move`].
/// 3. Matching pointer-up, window blur, a handler request, or host
///    cancellation runs [`SessionHandler::on_end`] once with the
///    corresponding [`SessionEndReason`].
///
/// The handler holds whatever payload the gesture needs (axis, anchor
/// index, grab offset, target binding) inside `self`. The framework
/// does not introspect the payload.
pub trait SessionHandler: Send + 'static {
    /// Called for every pointer-move event while the session is active.
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>);

    /// Called once when the session ends, for any reason.
    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason);
}

/// Required relationship between a session, gesture recognition, and capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionRouting {
    /// Sole positional owner. The host resets the initiating gesture arena
    /// when this session is promoted and routes moves / matching release to
    /// the session before gesture recognition. Pointer capture cannot coexist.
    Exclusive,
    /// Session cleanup cooperates with the gesture arena and may coexist with
    /// pointer capture. Gesture recognition remains first in routing order.
    Cooperative,
}

/// A live gesture session owned by [`InteractionState`](super::InteractionState).
///
/// The host ends every session on matching pointer-up or window blur; handlers
/// may also request an end and the host may cancel during ownership transfer.
/// The holder may disappear during reconciliation because the boxed handler is
/// the durable interaction payload.
pub struct PointerSession {
    /// Unique session identifier.
    pub id: SessionId,
    /// The pointer being driven by this session.
    pub pointer: PointerId,
    /// Durable element state used by the session handler. The host accepts the
    /// request only when this is the privately bound current element or one of
    /// its verified ancestors.
    pub holder: ElementId,
    /// Host-authenticated provenance for incremental layout attribution.
    /// Constructors seed it from `holder` for direct handler fixtures; the
    /// ownership-election path overwrites it from the private request writer
    /// before any callback is dispatched.
    layout_source: ElementId,
    /// Cursor position at session start, in window coordinates.
    pub origin: Point,
    /// Cursor pinned for the duration of the session, if any.
    pub cursor_lock: Option<CursorStyle>,
    /// Required routing policy relative to gesture recognition and capture.
    pub routing: SessionRouting,
    /// The gesture handler. Boxed for type erasure; `Send + 'static`.
    pub handler: Box<dyn SessionHandler>,
}

impl PointerSession {
    /// Construct an exclusive session with no cursor lock.
    pub fn exclusive(
        pointer: PointerId,
        holder: ElementId,
        origin: Point,
        handler: Box<dyn SessionHandler>,
    ) -> Self {
        Self::with_routing(pointer, holder, origin, handler, SessionRouting::Exclusive)
    }

    /// Construct a cooperative session with no cursor lock.
    pub fn cooperative(
        pointer: PointerId,
        holder: ElementId,
        origin: Point,
        handler: Box<dyn SessionHandler>,
    ) -> Self {
        Self::with_routing(
            pointer,
            holder,
            origin,
            handler,
            SessionRouting::Cooperative,
        )
    }

    fn with_routing(
        pointer: PointerId,
        holder: ElementId,
        origin: Point,
        handler: Box<dyn SessionHandler>,
        routing: SessionRouting,
    ) -> Self {
        Self {
            id: SessionId::new(),
            pointer,
            holder,
            layout_source: holder,
            origin,
            cursor_lock: None,
            routing,
            handler,
        }
    }

    /// Builder: set the cursor lock for the session.
    #[must_use]
    pub fn with_cursor_lock(mut self, cursor: CursorStyle) -> Self {
        self.cursor_lock = Some(cursor);
        self
    }

    #[inline]
    pub(crate) fn authenticate_layout_source(&mut self, requester: ElementId) {
        self.layout_source = requester;
    }

    #[inline]
    pub(crate) const fn layout_source(&self) -> ElementId {
        self.layout_source
    }
}

impl std::fmt::Debug for PointerSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PointerSession")
            .field("id", &self.id)
            .field("pointer", &self.pointer)
            .field("holder", &self.holder)
            .field("origin", &self.origin)
            .field("cursor_lock", &self.cursor_lock)
            .field("routing", &self.routing)
            .field("handler", &"<dyn SessionHandler>")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::MouseButton;

    /// A minimal handler used to drive the type checks below.
    ///
    /// It records the cursor at every move and the reason at end so
    /// tests can assert the dispatcher behavior in subsequent commits.
    struct SpyHandler {
        moves: Vec<Point>,
        ended: Option<SessionEndReason>,
    }

    impl SpyHandler {
        fn new() -> Self {
            Self {
                moves: Vec::new(),
                ended: None,
            }
        }
    }

    impl SessionHandler for SpyHandler {
        fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
            self.moves.push(ctx.cursor());
        }

        fn on_end(&mut self, _ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
            self.ended = Some(reason);
        }
    }

    #[test]
    fn session_id_is_unique_and_monotonic() {
        let a = SessionId::new();
        let b = SessionId::new();
        assert_ne!(a, b);
        assert!(b.raw() > a.raw());
    }

    #[test]
    fn session_records_constructor_arguments() {
        let pointer = PointerId::mouse_button(MouseButton::Left);
        let holder = ElementId::new();
        let origin = Point::new(12.0, 34.0);
        let session =
            PointerSession::exclusive(pointer, holder, origin, Box::new(SpyHandler::new()));

        assert_eq!(session.pointer, pointer);
        assert_eq!(session.holder, holder);
        assert_eq!(session.origin, origin);
        assert_eq!(session.routing, SessionRouting::Exclusive);
        assert!(session.cursor_lock.is_none());
    }

    #[test]
    fn named_constructors_record_explicit_routing_policy() {
        let pointer = PointerId::mouse_button(MouseButton::Left);
        let exclusive = PointerSession::exclusive(
            pointer,
            ElementId::new(),
            Point::ZERO,
            Box::new(SpyHandler::new()),
        );
        let cooperative = PointerSession::cooperative(
            pointer,
            ElementId::new(),
            Point::ZERO,
            Box::new(SpyHandler::new()),
        );

        assert_eq!(exclusive.routing, SessionRouting::Exclusive);
        assert_eq!(cooperative.routing, SessionRouting::Cooperative);
    }

    #[test]
    fn cursor_lock_builder_applies_override() {
        let session = PointerSession::exclusive(
            PointerId::mouse_button(MouseButton::Left),
            ElementId::new(),
            Point::ZERO,
            Box::new(SpyHandler::new()),
        )
        .with_cursor_lock(CursorStyle::Grabbing);

        assert_eq!(session.cursor_lock, Some(CursorStyle::Grabbing));
    }

    #[test]
    fn handler_receives_cursor_through_session_ctx() {
        let mut handler = SpyHandler::new();
        let holder = ElementId::new();
        let mut ctx = SessionCtx::new(Point::new(7.0, 9.0), holder);

        handler.on_move(&mut ctx);
        handler.on_move(&mut SessionCtx::new(Point::new(8.0, 10.0), holder));
        handler.on_end(
            &mut SessionCtx::new(Point::new(8.0, 10.0), holder),
            SessionEndReason::PointerUp,
        );

        assert_eq!(
            handler.moves,
            vec![Point::new(7.0, 9.0), Point::new(8.0, 10.0)]
        );
        assert_eq!(handler.ended, Some(SessionEndReason::PointerUp));
    }

    #[test]
    fn ctx_request_end_flips_end_requested_flag() {
        let mut ctx = SessionCtx::new(Point::ZERO, ElementId::new());
        assert!(!ctx.end_requested());
        ctx.request_end();
        assert!(ctx.end_requested());
    }

    #[test]
    fn request_writer_is_generation_and_container_bound() {
        let first = SessionRequestSink::new();
        let second = SessionRequestSink::new();
        let first_scope = first.begin(true);
        let second_scope = second.begin(true);
        let requester = ElementId::new();
        let writer = first.writer(first_scope, true).bind_to(requester);
        let session = PointerSession::exclusive(
            PointerId::mouse_button(MouseButton::Left),
            requester,
            Point::new(3.0, 4.0),
            Box::new(SpyHandler::new()),
        );
        let expected_id = session.id;
        assert!(writer.request(session));
        let mut drained = first.take(first_scope);
        assert_eq!(drained.pop().unwrap().session.id, expected_id);
        assert!(second.take(second_scope).is_empty());
        first.close(first_scope);
        second.close(second_scope);

        let stale = PointerSession::exclusive(
            PointerId::mouse_button(MouseButton::Left),
            ElementId::new(),
            Point::ZERO,
            Box::new(SpyHandler::new()),
        );
        assert!(!writer.request(stale));
    }

    #[test]
    fn request_writer_rejects_live_generation_on_another_thread() {
        let sink = SessionRequestSink::new();
        let scope = sink.begin(true);
        let requester = ElementId::new();
        let writer = sink.writer(scope, true).bind_to(requester);
        let accepted = std::thread::spawn(move || {
            writer.request(PointerSession::exclusive(
                PointerId::mouse_button(MouseButton::Left),
                requester,
                Point::ZERO,
                Box::new(SpyHandler::new()),
            ))
        })
        .join()
        .expect("request thread");

        assert!(!accepted);
        assert!(sink.take(scope).is_empty());
        sink.close(scope);
    }

    #[test]
    fn pointer_session_end_writer_is_bound_to_requester_generation_and_container() {
        let first = SessionRequestSink::new();
        let second = SessionRequestSink::new();
        let first_scope = first.begin(false);
        let second_scope = second.begin(false);
        let requester = ElementId::new();
        let unbound = first.writer(first_scope, false);
        let writer = unbound.clone().bind_to(requester);

        assert!(!unbound.request_pointer_session_end());
        assert!(writer.request_pointer_session_end());
        assert_eq!(
            first.take_pointer_session_end_requesters(first_scope),
            vec![requester],
        );
        assert!(
            second
                .take_pointer_session_end_requesters(second_scope)
                .is_empty(),
            "a request bound to one container cannot enter another container's generation",
        );
        first.close(first_scope);
        second.close(second_scope);

        let next_scope = first.begin(false);
        assert!(
            !writer.request_pointer_session_end(),
            "a writer retained past its exact generation must remain stale even while a new generation is live",
        );
        assert!(
            first
                .take_pointer_session_end_requesters(next_scope)
                .is_empty(),
        );
        first.close(next_scope);
    }

    #[test]
    fn pointer_session_end_writer_rejects_live_generation_on_another_thread() {
        let sink = SessionRequestSink::new();
        let scope = sink.begin(false);
        let writer = sink.writer(scope, false).bind_to(ElementId::new());

        let accepted = std::thread::spawn(move || writer.request_pointer_session_end())
            .join()
            .expect("pointer-session end request thread");

        assert!(!accepted);
        assert!(
            sink.take_pointer_session_end_requesters(scope).is_empty(),
            "cross-thread request must not enqueue authenticated provenance",
        );
        sink.close(scope);
    }

    #[test]
    fn debug_format_does_not_leak_handler_internals() {
        let session = PointerSession::exclusive(
            PointerId::mouse_button(MouseButton::Left),
            ElementId::new(),
            Point::new(1.0, 2.0),
            Box::new(SpyHandler::new()),
        );

        let formatted = format!("{session:?}");
        assert!(formatted.contains("PointerSession"));
        assert!(formatted.contains("<dyn SessionHandler>"));
    }

    #[test]
    fn session_id_default_allocates_fresh_id() {
        let a = SessionId::default();
        let b = SessionId::default();
        assert_ne!(a, b);
    }
}
