use std::time::Instant;

use super::{AtomicU64, ElementId, KeyboardEvent, MouseButton, Ordering, ScrollDelta};
use crate::input::CommandScope;
use crate::layout::Point;

/// Event timestamp with two monotonic times and a serializable tick counter.
///
/// This provides three pieces of timing information:
/// - `instant`: when the input happened (the OS event time, or the receive
///   time), for latency measurement (not serializable)
/// - `received`: when the main thread received the input, on which the
///   frame scheduler schedules it (not serializable)
/// - `tick`: Monotonic counter for replay, logging, and serialization
///
/// # Usage
///
/// ```ignore
/// let ts = EventTimestamp::now();
/// let later = EventTimestamp::now();
/// let elapsed = later.duration_since(ts);
/// ```
///
/// Input from the OS uses [`Self::from_os`] with the OS event time and the
/// receive time; `now` is the receive time for both. [`Self::new`] takes
/// all three, for input made with chosen times.
#[derive(Debug, Clone, Copy)]
pub struct EventTimestamp {
    /// When the input happened, for latency measurement: the OS event time
    /// the host stamped, or the receive time for input without one it
    /// could trust.
    ///
    /// This is NOT serializable and NOT stable across process restarts.
    /// Use for measuring durations and detecting double-clicks.
    pub instant: Instant,

    /// When the host's main thread received the input. The frame scheduler
    /// schedules input on this time, never on `instant`, which precedes it
    /// by the OS's dispatch delay. Equal to `instant` for input without an
    /// OS event time.
    pub received: Instant,

    /// Monotonic tick counter for replay and logging.
    ///
    /// This is serializable and strictly increasing within a process.
    /// Use for event ordering and deterministic replay.
    pub tick: u64,

    /// What the host knew of the OS event time, for frame records
    /// (`metrics`; zero-sized without it).
    os: OsStamp,
}

/// What the host's event clock knew of an input's OS event time.
///
/// Only frame records read it, so without `metrics` it is zero-sized and
/// the clock fills nothing in.
#[cfg(feature = "metrics")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct OsStamp {
    /// Why the event time is, or is not, the OS time.
    pub(crate) cause: kui_frame::timings::OsEventTime,
    /// The converted OS time the clock had but did not use.
    pub(crate) unused: Option<Instant>,
}

#[cfg(feature = "metrics")]
impl OsStamp {
    /// No OS time known yet: the stamp of input that carries none.
    pub(crate) const NONE: Self = Self {
        cause: kui_frame::timings::OsEventTime::Injected,
        unused: None,
    };
}

/// Zero-sized without `metrics`: nothing reads it.
#[cfg(not(feature = "metrics"))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct OsStamp;

#[cfg(not(feature = "metrics"))]
impl OsStamp {
    /// Nothing to know without `metrics`.
    pub(crate) const NONE: Self = Self;
}

/// The next event tick: unique and increasing within the process.
#[inline]
fn next_tick() -> u64 {
    static TICK: AtomicU64 = AtomicU64::new(0);
    TICK.fetch_add(1, Ordering::Relaxed)
}

impl EventTimestamp {
    /// Create a new timestamp at the current time, which is both the event
    /// time and the receive time.
    ///
    /// Each call increments the global tick counter, ensuring unique ticks.
    ///
    /// With the `metrics` feature it pins the FrameTimings epoch
    /// ([`kui_frame::timings::timing_epoch`]) before it reads the clock, so every
    /// event instant is at or after the epoch by construction. After the
    /// first call that costs one `OnceLock` read and never allocates.
    #[inline]
    pub fn now() -> Self {
        #[cfg(feature = "metrics")]
        kui_frame::timings::timing_epoch();
        let now = Instant::now();
        Self {
            instant: now,
            received: now,
            tick: next_tick(),
            os: OsStamp::NONE,
        }
    }

    /// A timestamp with the given times and tick, for input made with
    /// chosen times (tests, replay, an injector that stamps before it
    /// sends). It carries no OS event, as [`Self::now`]'s does not.
    #[inline]
    pub fn new(instant: Instant, received: Instant, tick: u64) -> Self {
        Self {
            instant,
            received,
            tick,
            os: OsStamp::NONE,
        }
    }

    /// A timestamp at the instant the OS reported for the event, received by
    /// the main thread at `received`. The host's event clock maps
    /// `NSEvent.timestamp` onto `Instant` and calls this with the receive
    /// time it read beside it.
    ///
    /// Each call takes a new tick, as [`Self::now`] does. With the `metrics`
    /// feature an instant before the FrameTimings epoch
    /// ([`kui_frame::timings::timing_epoch`]) is raised to it, so every event
    /// instant is still at or after the epoch. `received` is kept as given:
    /// it times scheduling, not latency.
    #[inline]
    pub fn from_os(instant: Instant, received: Instant) -> Self {
        #[cfg(feature = "metrics")]
        let instant = instant.max(kui_frame::timings::timing_epoch());
        Self {
            instant,
            received,
            tick: next_tick(),
            os: OsStamp::NONE,
        }
    }

    /// The same timestamp with what the event clock knew of the OS time.
    #[cfg_attr(not(feature = "metrics"), allow(dead_code))]
    #[inline]
    pub(crate) const fn with_os_stamp(mut self, os: OsStamp) -> Self {
        self.os = os;
        self
    }

    /// What the event clock knew of the OS time (`metrics`).
    #[cfg(feature = "metrics")]
    #[inline]
    pub(crate) const fn os_stamp(&self) -> OsStamp {
        self.os
    }

    /// Duration since an earlier timestamp.
    ///
    /// # Panics
    ///
    /// Panics if `earlier` is actually later than `self`.
    #[inline]
    pub fn duration_since(&self, earlier: Self) -> std::time::Duration {
        self.instant.duration_since(earlier.instant)
    }

    /// Elapsed time since this timestamp was created.
    #[inline]
    pub fn elapsed(&self) -> std::time::Duration {
        self.instant.elapsed()
    }
}

impl Default for EventTimestamp {
    fn default() -> Self {
        Self::now()
    }
}

impl PartialEq for EventTimestamp {
    fn eq(&self, other: &Self) -> bool {
        // Compare by tick for deterministic equality
        self.tick == other.tick
    }
}

impl Eq for EventTimestamp {}

/// Phase of event propagation in the three-phase model.
///
/// Events propagate through the element tree in three phases:
///
/// 1. **Capture**: Event travels from root toward target. Parents can intercept.
/// 2. **Target**: Event is delivered to the element directly under the pointer.
/// 3. **Bubble**: Event travels from target back to root. Parents can react.
///
/// ```text
/// Root ─────┐
///           │ CAPTURE (root → target)
///           ▼
/// Parent ───┤
///           │
///           ▼
/// Child (TARGET)
///           │
///           ▼ BUBBLE (target → root)
/// Parent ───┤
///           │
///           ▼
/// Root ─────┘
/// ```
///
/// This model mirrors the DOM event system, enabling patterns like:
/// - Parent intercepting child events (capture phase)
/// - Parent reacting to unhandled child events (bubble phase)
/// - Modal dialogs that capture all events
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventPhase {
    /// Event is traveling from root toward target.
    Capture,
    /// Event is being delivered to the target element.
    #[default]
    Target,
    /// Event is traveling from target back to root.
    Bubble,
}

/// Context provided to event handlers during three-phase dispatch.
///
/// This context allows handlers to understand where the event came from,
/// which element was the original target, and the current phase.
#[derive(Debug, Clone)]
pub struct EventContext {
    /// Current phase of event propagation.
    pub phase: EventPhase,
    /// The element that was the original target of this event.
    pub target_id: ElementId,
    /// The element currently receiving this event (may differ from target during capture/bubble).
    pub current_id: Option<ElementId>,
    /// Container/generation-bound ownership request writer. Host-created
    /// contexts carry one; public/test contexts intentionally do not.
    session_requests: Option<crate::interaction::SessionRequestWriter>,
}

impl EventContext {
    /// Create a new event context.
    pub fn new(phase: EventPhase, target_id: ElementId) -> Self {
        Self {
            phase,
            target_id,
            current_id: None,
            session_requests: None,
        }
    }

    /// Create a context with current element set.
    pub fn with_current(mut self, id: ElementId) -> Self {
        self.current_id = Some(id);
        self
    }

    /// Create a context with optional current element.
    ///
    /// This is useful when the current element may or may not have an ID
    /// (e.g., layout containers don't have IDs, interactive elements do).
    pub fn with_current_opt(mut self, id: Option<ElementId>) -> Self {
        self.current_id = id;
        self
    }

    pub(crate) fn with_session_requests(
        mut self,
        writer: Option<crate::interaction::SessionRequestWriter>,
    ) -> Self {
        // Bind provenance while the context is still entirely host-owned.
        // `current_id` is public event metadata and may be rewritten on a
        // retained clone; the private writer keeps the authenticated identity
        // captured here.
        self.session_requests = writer
            .zip(self.current_id)
            .map(|(writer, requester)| writer.bind_to(requester));
        self
    }

    /// Build a target-phase context with a stable placeholder id.
    ///
    /// Tests that exercise an element's event handler in isolation use this
    /// to avoid hand-constructing a context for every call. The id is a
    /// fixed sentinel (`ElementId::from_raw(0)`) so that equality checks
    /// between contexts produced by separate calls succeed; if a test cares
    /// about the actual capture target id, it should construct an
    /// `EventContext` explicitly with the element's real id instead.
    /// Production dispatch paths must never use this — they already know
    /// the real target id.
    #[doc(hidden)]
    pub fn test_default() -> Self {
        let id = ElementId::from_raw(0);
        Self::new(EventPhase::Target, id).with_current(id)
    }

    /// Ask the dispatcher to start `session` after this handler returns.
    ///
    /// Host-created contexts append to their container's active dispatch
    /// generation. A context created directly by user/test code, copied past
    /// the end of its dispatch, moved to another thread, or retained after its
    /// container is dropped is rejected and cannot create ghost ownership.
    /// `session.holder` must be the element identity the host privately bound
    /// for the current handler or one of its verified ancestors; rewriting
    /// public context metadata cannot grant a sibling/descendant holder or
    /// scoped-layout authority. Holder authorization occurs when the host
    /// resolves the election; unauthorized requests end once with
    /// `ExternalCancel` and are never promoted.
    /// Valid requests preserve capture/target/bubble delivery order; the host
    /// ends every non-winning request once with `ExternalCancel`.
    #[inline]
    #[must_use = "a rejected session request did not enter host ownership; reset local press/drag state"]
    pub fn request_session(&self, session: crate::interaction::PointerSession) -> bool {
        self.session_requests
            .as_ref()
            .is_some_and(|writer| writer.request(session))
    }

    #[inline]
    fn request_pointer_session_end(&self) -> bool {
        self.session_requests
            .as_ref()
            .is_some_and(crate::interaction::SessionRequestWriter::request_pointer_session_end)
    }
}

/// Context provided when a resolved keyboard command is dispatched.
#[derive(Debug, Clone)]
pub struct CommandContext {
    /// Scope that won command resolution.
    pub scope: CommandScope,
    /// Focused element at the time of resolution, if any.
    pub focused_id: Option<ElementId>,
    /// Element currently receiving the command.
    pub current_id: Option<ElementId>,
}

impl CommandContext {
    /// Create a new command context.
    pub fn new(scope: CommandScope, focused_id: Option<ElementId>) -> Self {
        Self {
            scope,
            focused_id,
            current_id: None,
        }
    }

    /// Create a context with current element set.
    pub fn with_current(mut self, id: ElementId) -> Self {
        self.current_id = Some(id);
        self
    }

    /// Create a context with optional current element.
    pub fn with_current_opt(mut self, id: Option<ElementId>) -> Self {
        self.current_id = id;
        self
    }
}

/// Whether event propagation should continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventDisposition {
    /// Event was not handled.
    #[default]
    Ignored,
    /// Event was handled and propagation may continue.
    Handled,
    /// Event was handled and propagation must stop immediately.
    StopPropagation,
}

/// Framework work requested by an event handler.
///
/// This is a compact bitset rather than a severity enum because the axes are
/// independent: a scroll offset can require paint plus hit-test refresh without
/// layout, while an accessibility action can update assistive metadata without
/// changing pixels. Higher-level helpers keep the conservative implications
/// explicit: rebuild and layout both imply paint, hit-test, and accessibility
/// refreshes before the next frame is considered settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventInvalidation {
    bits: u8,
}

impl EventInvalidation {
    const REBUILD_BIT: u8 = 1 << 0;
    const LAYOUT_BIT: u8 = 1 << 1;
    const PAINT_BIT: u8 = 1 << 2;
    const HIT_TEST_BIT: u8 = 1 << 3;
    const ACCESSIBILITY_BIT: u8 = 1 << 4;

    /// No framework work is needed.
    pub const NONE: Self = Self { bits: 0 };
    /// Re-run view reconciliation before layout and paint.
    pub const REBUILD: Self = Self {
        bits: Self::REBUILD_BIT,
    };
    /// Recompute layout before repainting.
    pub const LAYOUT: Self = Self {
        bits: Self::LAYOUT_BIT,
    };
    /// Repaint without recomputing layout.
    pub const PAINT: Self = Self {
        bits: Self::PAINT_BIT,
    };
    /// Refresh hit-test/spatial data without forcing layout.
    pub const HIT_TEST: Self = Self {
        bits: Self::HIT_TEST_BIT,
    };
    /// Refresh accessibility metadata.
    pub const ACCESSIBILITY: Self = Self {
        bits: Self::ACCESSIBILITY_BIT,
    };

    /// Combine independent invalidation requests.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self {
            bits: self.bits | other.bits,
        }
    }

    /// Return true if this request contains all bits from `other`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        self.bits & other.bits == other.bits
    }

    /// Return true when no framework work is requested.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.bits == 0
    }

    /// Raw invalidation bits for diagnostics.
    #[inline]
    pub const fn bits(self) -> u8 {
        self.bits
    }

    /// Return true when reconciliation must run.
    #[inline]
    pub const fn needs_rebuild(self) -> bool {
        self.contains(Self::REBUILD)
    }

    /// Return true when layout must run before paint.
    #[inline]
    pub const fn needs_layout(self) -> bool {
        self.needs_rebuild() || self.contains(Self::LAYOUT)
    }

    /// Return true when pixels must be presented.
    #[inline]
    pub const fn needs_paint(self) -> bool {
        self.needs_layout() || self.contains(Self::PAINT)
    }

    /// Return true when hit-test/spatial data must be refreshed.
    #[inline]
    pub const fn needs_hit_test(self) -> bool {
        self.needs_layout() || self.contains(Self::HIT_TEST)
    }

    /// Return true when accessibility metadata must be refreshed.
    #[inline]
    pub const fn needs_accessibility(self) -> bool {
        self.needs_layout() || self.contains(Self::ACCESSIBILITY)
    }
}

impl Default for EventInvalidation {
    #[inline]
    fn default() -> Self {
        Self::NONE
    }
}

/// Pointer capture change requested by an event handler.
///
/// # Resolution rule across phases
///
/// Three-phase dispatch (capture → target → bubble) calls multiple handlers
/// for one event. Each handler returns its own [`EventOutcome`], which the
/// dispatcher folds together with [`EventOutcome::or`]. For `capture`, the
/// rule is **last explicit (non-`None`) request wins**:
///
/// - A handler that returns [`EventCapture::None`] does not affect any
///   capture intent set by an earlier phase — that intent flows through.
/// - A handler that returns [`EventCapture::Capture`], [`EventCapture::Release`],
///   or [`EventCapture::ReleaseTarget`] **overrides** any earlier intent.
/// - Because dispatch order is capture → target → bubble, a target-phase
///   request beats capture-phase, and a bubble-phase request beats both.
///
/// In practice that mirrors native UI toolkits: the innermost element
/// directly handling the event has the final say on capture, and an
/// ancestor in the bubble phase can still override (e.g., a scroll
/// container claiming the drag away from a child button).
///
/// Capture always names the explicit element id. The previous phase-
/// ambiguous `Current` sentinel was eliminated by construction:
/// every handler receives an [`EventContext`] carrying its own id, so
/// [`EventOutcome::capture_current`] is the public path for emitting a
/// capture request — and the only path, now that no widget needs to
/// redirect capture to an ancestor. A host-managed [`PointerSession`] can
/// instead hold a non-hit-testing ancestor and explicitly declares whether it
/// owns routing exclusively or cooperates with this capture channel.
///
/// [`PointerSession`]: crate::interaction::PointerSession
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventCapture {
    /// Keep the current capture state unchanged. Does not override an earlier
    /// phase's explicit request.
    #[default]
    None,
    /// Capture pointer events for the named element. The id is fully resolved
    /// at outcome construction time; the dispatcher does not perform any
    /// late-binding rewrite.
    Capture(ElementId),
    /// Release the current capture, regardless of which element owns it.
    Release,
    /// Release capture only when this element currently owns it. Useful when
    /// a handler wants to clean up its own capture without disturbing a
    /// capture that belongs to a different element.
    ReleaseTarget(ElementId),
}

/// Keyboard focus change requested by an event handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventFocus {
    /// Keep the current focus state unchanged.
    #[default]
    None,
    /// Move keyboard focus to the specified element.
    Focus(ElementId),
    /// Clear keyboard focus from the current focus domain.
    Clear,
}

/// Structured outcome of handling an event.
///
/// Handling, invalidation, pointer capture, and keyboard focus are independent
/// so a handler can request layout while also capturing the pointer, stop
/// propagation without changing visuals, or move focus without conflating that
/// request with redraw scheduling.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EventOutcome {
    /// Event handling and propagation result.
    pub disposition: EventDisposition,
    /// Visual invalidation requested by the handler.
    pub invalidation: EventInvalidation,
    /// Pointer capture change requested by the handler.
    pub capture: EventCapture,
    /// Keyboard focus change requested by the handler.
    pub focus: EventFocus,
    /// Whether this fold contains an authenticated request to end the active
    /// pointer session. Requester identities live only in the private,
    /// generation-bound host sink so one phase cannot overwrite another.
    pub(crate) pointer_session_end_requested: bool,
    /// Element whose layout state changed. Framework composites use this to
    /// request an incremental relayout; `None` keeps the conservative full
    /// relayout behavior for unattributed/custom outcomes.
    #[doc(hidden)]
    pub layout_target: Option<ElementId>,
    /// Element whose handler/session produced `layout_target`. Set only by
    /// framework callback/session dispatch, so callers cannot directly forge
    /// the relationship that authorizes incremental layout.
    pub(crate) layout_source: Option<ElementId>,
    /// Rigid translation rooted at a framework-declared moving content child.
    /// The named root and all descendants move while its parent viewport and
    /// sibling chrome remain stationary. Kept crate-private so custom outcomes
    /// cannot incorrectly opt into the spatial fast path; unattributed
    /// `HIT_TEST` invalidation always uses the sound live-tree fallback.
    pub(crate) translated_subtree: Option<TranslatedSubtree>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TranslatedSubtree {
    pub(crate) root_id: ElementId,
    pub(crate) delta: Point,
}

impl EventOutcome {
    /// Event was not handled.
    #[inline]
    pub const fn ignored() -> Self {
        Self {
            disposition: EventDisposition::Ignored,
            invalidation: EventInvalidation::NONE,
            capture: EventCapture::None,
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Event was handled without requesting redraw or layout.
    #[inline]
    pub const fn handled() -> Self {
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::NONE,
            capture: EventCapture::None,
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Event was handled and the source element needs to repaint.
    ///
    /// The framework auto-marks the element whose handler returned this
    /// outcome as paint-dirty (sets `DirtyFlags::needs_paint`),
    /// invalidating its primitive cache. The window-level redraw signal
    /// is also fired. You do **NOT** need to call
    /// `self.dirty.mark_paint()` separately from the handler — the
    /// dispatch sites in `event_dispatch/{pointer, capture, mod, focus,
    /// gestures}.rs` do it for you immediately after the handler
    /// returns.
    ///
    /// Use this when the handler mutated visual state but layout is
    /// unaffected (hover, focus ring, custom-paint state change). Use
    /// [`EventOutcome::layout`](Self::layout) when geometry changed, or
    /// [`EventOutcome::rebuild`](Self::rebuild) when the view body
    /// itself needs to re-run.
    ///
    /// See ADR-016 for the full PAINT-outcome contract.
    #[inline]
    pub const fn redraw() -> Self {
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::PAINT,
            capture: EventCapture::None,
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Event was handled and requires reconciliation before redraw.
    #[inline]
    pub const fn rebuild() -> Self {
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::REBUILD,
            capture: EventCapture::None,
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Event was handled and requires layout before redraw.
    #[inline]
    pub const fn layout() -> Self {
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::LAYOUT,
            capture: EventCapture::None,
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Event was handled and requires only hit-test/spatial refresh.
    #[inline]
    pub const fn hit_test() -> Self {
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::HIT_TEST,
            capture: EventCapture::None,
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Event was handled and requires only accessibility metadata refresh.
    #[inline]
    pub const fn accessibility() -> Self {
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::ACCESSIBILITY,
            capture: EventCapture::None,
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Event was handled and propagation must stop.
    #[inline]
    pub const fn stop() -> Self {
        Self {
            disposition: EventDisposition::StopPropagation,
            invalidation: EventInvalidation::NONE,
            capture: EventCapture::None,
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Element requests pointer capture for the element receiving this event.
    ///
    /// Reads the current element id from the supplied [`EventContext`], so
    /// the resulting outcome carries an explicit `ElementId`. Falls back to
    /// `ctx.target_id` when `ctx.current_id` is `None` — this is correct for
    /// the target phase, where `current_id` and `target_id` are the same.
    ///
    /// Resolution: see [`EventCapture`] — a later-phase explicit request
    /// (target or bubble) overrides this if both are returned for the same
    /// event.
    #[inline]
    pub const fn capture_current(ctx: &EventContext) -> Self {
        let id = match ctx.current_id {
            Some(id) => id,
            None => ctx.target_id,
        };
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::NONE,
            capture: EventCapture::Capture(id),
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Request that the host end its active pointer session after the current
    /// event dispatch finishes, delivering
    /// [`SessionEndReason::HandlerRequested`](crate::interaction::SessionEndReason::HandlerRequested)
    /// to the session's `on_end` callback.
    ///
    /// Authorization comes from the private container/generation binding in
    /// `ctx`, never from its public `current_id`. The host accepts the request
    /// only when the current handler is the live session holder or a verified
    /// descendant of that holder — the same descendant-to-ancestor ownership
    /// relationship used when electing a session. Ancestors of the holder,
    /// siblings, unrelated elements, forged contexts, and contexts retained
    /// past their dispatch generation cannot end it.
    ///
    /// An unbound or stale context produces [`Self::ignored`]. There is no
    /// public arbitrary-id constructor for this side effect.
    #[inline]
    pub fn end_pointer_session_current(ctx: &EventContext) -> Self {
        let pointer_session_end_requested = ctx.request_pointer_session_end();
        Self {
            disposition: if pointer_session_end_requested {
                EventDisposition::Handled
            } else {
                EventDisposition::Ignored
            },
            invalidation: EventInvalidation::NONE,
            capture: EventCapture::None,
            focus: EventFocus::None,
            pointer_session_end_requested,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Element releases pointer capture.
    #[inline]
    pub const fn release() -> Self {
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::NONE,
            capture: EventCapture::Release,
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Element releases capture only if the captured element matches this ID.
    #[inline]
    pub const fn release_target(id: ElementId) -> Self {
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::NONE,
            capture: EventCapture::ReleaseTarget(id),
            focus: EventFocus::None,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Element requests keyboard focus for a specific element.
    #[inline]
    pub const fn focus(id: ElementId) -> Self {
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::NONE,
            capture: EventCapture::None,
            focus: EventFocus::Focus(id),
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Element requests that keyboard focus be cleared.
    #[inline]
    pub const fn clear_focus() -> Self {
        Self {
            disposition: EventDisposition::Handled,
            invalidation: EventInvalidation::NONE,
            capture: EventCapture::None,
            focus: EventFocus::Clear,
            pointer_session_end_requested: false,
            layout_target: None,
            layout_source: None,
            translated_subtree: None,
        }
    }

    /// Return this outcome with an additional invalidation request.
    #[inline]
    pub const fn with_invalidation(mut self, invalidation: EventInvalidation) -> Self {
        self.invalidation = self.invalidation.union(invalidation);
        if matches!(self.disposition, EventDisposition::Ignored) && !invalidation.is_empty() {
            self.disposition = EventDisposition::Handled;
        }
        self
    }

    /// Propose the element whose geometry/state changed for incremental layout.
    ///
    /// The host binds the outcome to the element handler or pointer-session
    /// holder that produced it, then accepts `id` only when the retained layout
    /// topology proves it is that source or one of its ancestors. Unknown,
    /// stale, descendant, or unrelated targets take the conservative full
    /// relayout path; naming an arbitrary id can never suppress layout work.
    #[doc(hidden)]
    #[inline]
    pub const fn with_layout_target(mut self, id: ElementId) -> Self {
        self.layout_target = Some(id);
        self
    }

    /// Bind a requested layout target to the handler/session that produced it.
    /// Only framework dispatch can supply this provenance; target validation
    /// happens when the outcome is applied against retained mounted topology.
    #[inline]
    pub(crate) const fn with_layout_source(mut self, id: ElementId) -> Self {
        if self.needs_layout() {
            self.layout_source = Some(id);
        }
        self
    }

    /// Attribute a hit-test invalidation to one moving content subtree.
    ///
    /// `root_id` names the actual moving content child. That root and every
    /// descendant inclusively inherit the exact window-space `delta`; its
    /// parent viewport and sibling chrome remain stationary. The host accepts
    /// the attribution only when the live parent declares this exact child via
    /// `rigid_translation_child_index`, then revalidates every query candidate
    /// against live identity, bounds, clipping, and hit capabilities. An
    /// unresolved or undeclared root, changed topology, or unattributed
    /// mutation falls back to the conservative live-tree query.
    #[doc(hidden)]
    #[inline]
    pub(crate) const fn with_translated_subtree(
        mut self,
        root_id: ElementId,
        delta: Point,
    ) -> Self {
        self.invalidation = self.invalidation.union(EventInvalidation::HIT_TEST);
        if matches!(self.disposition, EventDisposition::Ignored) {
            self.disposition = EventDisposition::Handled;
        }
        self.translated_subtree = Some(TranslatedSubtree { root_id, delta });
        self
    }

    /// Return this outcome with the `StopPropagation` disposition so the
    /// remaining phase walk halts.
    ///
    /// Useful for layering on top of other builders, e.g.
    /// `EventOutcome::capture_current(ctx).stop_propagation()` to consume the
    /// event AND request capture from a single capture-phase handler.
    #[inline]
    pub const fn stop_propagation(mut self) -> Self {
        self.disposition = EventDisposition::StopPropagation;
        self
    }

    /// Return this outcome with a pointer capture change.
    #[inline]
    pub const fn with_capture(mut self, capture: EventCapture) -> Self {
        self.capture = capture;
        if matches!(self.disposition, EventDisposition::Ignored)
            && !matches!(capture, EventCapture::None)
        {
            self.disposition = EventDisposition::Handled;
        }
        self
    }

    /// Return this outcome with a keyboard focus change.
    #[inline]
    pub const fn with_focus(mut self, focus: EventFocus) -> Self {
        self.focus = focus;
        if matches!(self.disposition, EventDisposition::Ignored)
            && !matches!(focus, EventFocus::None)
        {
            self.disposition = EventDisposition::Handled;
        }
        self
    }

    /// Check if the event was handled or requested framework side effects.
    #[inline]
    pub const fn is_handled(&self) -> bool {
        !matches!(self.disposition, EventDisposition::Ignored)
            || !self.invalidation.is_empty()
            || !matches!(self.capture, EventCapture::None)
            || !matches!(self.focus, EventFocus::None)
            || self.pointer_session_end_requested
    }

    /// Check if this outcome requests reconciliation.
    #[inline]
    pub const fn needs_rebuild(&self) -> bool {
        self.invalidation.needs_rebuild()
    }

    /// Check if this outcome requests a redraw.
    #[inline]
    pub const fn needs_redraw(&self) -> bool {
        self.invalidation.needs_paint()
    }

    /// Check if this outcome requests layout before redraw.
    #[inline]
    pub const fn needs_layout(&self) -> bool {
        self.invalidation.needs_layout()
    }

    /// Check if this outcome requests hit-test/spatial data refresh.
    #[inline]
    pub const fn needs_hit_test(&self) -> bool {
        self.invalidation.needs_hit_test()
    }

    /// Check if this outcome requests accessibility metadata refresh.
    #[inline]
    pub const fn needs_accessibility(&self) -> bool {
        self.invalidation.needs_accessibility()
    }

    /// Check if the event was ignored and requested no side effects.
    #[inline]
    pub const fn is_ignored(&self) -> bool {
        !self.is_handled()
    }

    /// Check if this outcome stops propagation.
    #[inline]
    pub const fn stops_propagation(&self) -> bool {
        matches!(self.disposition, EventDisposition::StopPropagation)
    }

    /// Check if this outcome requests capture.
    #[inline]
    pub const fn is_capture_request(&self) -> bool {
        matches!(self.capture, EventCapture::Capture(_))
    }

    /// Check if this outcome requests capture for an explicit element id.
    #[inline]
    pub const fn is_captured(&self) -> bool {
        matches!(self.capture, EventCapture::Capture(_))
    }

    /// Check if this outcome releases capture.
    #[inline]
    pub const fn is_release_request(&self) -> bool {
        matches!(
            self.capture,
            EventCapture::Release | EventCapture::ReleaseTarget(_)
        )
    }

    /// Check if this outcome releases capture unconditionally.
    #[inline]
    pub const fn is_released(&self) -> bool {
        matches!(self.capture, EventCapture::Release)
    }

    /// Get the capture target id if this is a capture request.
    #[inline]
    pub const fn capture_target(&self) -> Option<ElementId> {
        match self.capture {
            EventCapture::Capture(id) => Some(id),
            EventCapture::None | EventCapture::Release | EventCapture::ReleaseTarget(_) => None,
        }
    }

    /// Get the release target if this is a conditional release.
    #[inline]
    pub const fn release_target_id(&self) -> Option<ElementId> {
        match self.capture {
            EventCapture::ReleaseTarget(id) => Some(id),
            EventCapture::None | EventCapture::Capture(_) | EventCapture::Release => None,
        }
    }

    /// Get the requested focus target, if any.
    #[inline]
    pub const fn focus_target(&self) -> Option<ElementId> {
        match self.focus {
            EventFocus::Focus(id) => Some(id),
            EventFocus::None | EventFocus::Clear => None,
        }
    }

    /// Check if this outcome requests focus to be cleared.
    #[inline]
    pub const fn clears_focus(&self) -> bool {
        matches!(self.focus, EventFocus::Clear)
    }

    /// Combine two outcomes.
    ///
    /// Propagation stop wins over handled, layout wins over redraw, and pointer
    /// capture changes use native-style "last explicit request wins" semantics.
    #[inline]
    pub fn or(self, other: Self) -> Self {
        let (layout_target, layout_source) = match (self.needs_layout(), other.needs_layout()) {
            (false, false) => (None, None),
            (true, false) => (self.layout_target, self.layout_source),
            (false, true) => (other.layout_target, other.layout_source),
            (true, true)
                if self.layout_target == other.layout_target
                    && self.layout_source == other.layout_source =>
            {
                (self.layout_target, self.layout_source)
            }
            // Two distinct or partly-unattributed layout mutations cannot be
            // represented by one Copy outcome. Fall back to the full path.
            (true, true) => (None, None),
        };
        let translated_subtree = match (self.needs_hit_test(), other.needs_hit_test()) {
            (false, false) => None,
            (true, false) => self.translated_subtree,
            (false, true) => other.translated_subtree,
            (true, true) if self.translated_subtree == other.translated_subtree => {
                self.translated_subtree
            }
            // Multiple or unattributed geometry mutations cannot be represented
            // as one rigid subtree translation. The host uses its sound
            // live-tree fallback for this outcome.
            (true, true) => None,
        };
        Self {
            disposition: merge_disposition(self.disposition, other.disposition),
            invalidation: self.invalidation.union(other.invalidation),
            capture: if matches!(other.capture, EventCapture::None) {
                self.capture
            } else {
                other.capture
            },
            focus: if matches!(other.focus, EventFocus::None) {
                self.focus
            } else {
                other.focus
            },
            pointer_session_end_requested: self.pointer_session_end_requested
                || other.pointer_session_end_requested,
            layout_target,
            layout_source,
            translated_subtree,
        }
    }
}

impl From<bool> for EventOutcome {
    #[inline]
    fn from(handled: bool) -> Self {
        if handled {
            Self::handled()
        } else {
            Self::ignored()
        }
    }
}

const fn merge_disposition(first: EventDisposition, second: EventDisposition) -> EventDisposition {
    match (first, second) {
        (EventDisposition::StopPropagation, _) | (_, EventDisposition::StopPropagation) => {
            EventDisposition::StopPropagation
        }
        (EventDisposition::Handled, _) | (_, EventDisposition::Handled) => {
            EventDisposition::Handled
        }
        (EventDisposition::Ignored, EventDisposition::Ignored) => EventDisposition::Ignored,
    }
}

/// Reason for a framework element focus transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusReason {
    /// Focus changed because of pointer input.
    Pointer,
    /// Focus changed because of keyboard traversal.
    Keyboard,
    /// Focus changed because code requested it.
    Programmatic,
    /// Focus changed because an accessibility action requested it.
    Accessibility,
    /// Focus was cleared because the target disappeared or became unavailable.
    Removed,
    /// Focus was cleared because a press landed outside the focused
    /// element's bounds and that element opted into
    /// `blur_on_outside_press`.
    OutsidePress,
}

/// Input events delivered to elements.
#[derive(Debug, Clone)]
pub enum InputEvent {
    /// Mouse moved to a position.
    MouseMoved {
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    },

    /// Mouse button pressed or released.
    MouseButton {
        button: MouseButton,
        pressed: bool,
        /// Modifier state at the time of the click.
        ///
        /// Tracked by the event loop alongside `KeyboardEvent::Pressed`
        /// modifiers so that Ctrl-click, Shift-click, and similar
        /// chorded gestures can be recognized at the consumer level
        /// without re-implementing modifier tracking per element.
        modifiers: crate::input::Modifiers,
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    },

    /// Pointer entered an element's bounds.
    ///
    /// This event is synthesized by KUI's hover router after a fresh pointer
    /// position has been hit-tested. Platform/host window re-entry uses
    /// [`InputEvent::WindowPointerEntered`] instead because native backends do
    /// not consistently provide a trustworthy current coordinate there.
    PointerEntered {
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    },

    /// Pointer re-entered the host window.
    ///
    /// This event is a host/window lifecycle signal, not an element hover
    /// signal. It intentionally carries no position; the container clears stale
    /// pointer-derived state and waits for a fresh [`InputEvent::MouseMoved`]
    /// before hit-testing.
    WindowPointerEntered { timestamp: EventTimestamp },

    /// Mouse left the element's bounds.
    MouseLeft { timestamp: EventTimestamp },

    /// Element lost pointer capture without a normal button release.
    PointerCaptureLost { timestamp: EventTimestamp },

    /// Keyboard event.
    Keyboard {
        event: KeyboardEvent,
        timestamp: EventTimestamp,
    },

    /// IME preedit/composition text changed.
    ///
    /// `cursor` is the optional byte range reported by the platform inside the
    /// preedit string. Empty `preedit` clears the active composition.
    ImeComposition {
        preedit: String,
        cursor: Option<(usize, usize)>,
        timestamp: EventTimestamp,
    },

    /// IME committed text.
    ///
    /// Text controls should insert this into their editable value and clear any
    /// active composition.
    ImeCommit {
        text: String,
        timestamp: EventTimestamp,
    },

    /// IME composition is now available for the focused control.
    ///
    /// Most controls don't need to react — the platform fires this when the
    /// IME becomes ready to compose for the focused window. Composition then
    /// arrives via [`InputEvent::ImeComposition`] /
    /// [`InputEvent::ImeCommit`].
    ImeEnabled { timestamp: EventTimestamp },

    /// IME composition was disabled or torn down (input method change,
    /// window blur, language switch).
    ///
    /// Text controls must clear any pending preedit state — the OS will not
    /// send a follow-up composition or commit, so a stale preedit overlay
    /// would otherwise persist indefinitely.
    ImeDisabled { timestamp: EventTimestamp },

    /// Element gained focus.
    FocusGained {
        reason: FocusReason,
        /// Whether the element should show visible focus chrome.
        visible: bool,
        timestamp: EventTimestamp,
    },

    /// The focused element's visible focus chrome changed without changing
    /// the semantic focus target.
    FocusVisibilityChanged {
        reason: FocusReason,
        visible: bool,
        timestamp: EventTimestamp,
    },

    /// Element lost focus.
    FocusLost {
        reason: FocusReason,
        timestamp: EventTimestamp,
    },

    /// OS window gained focus.
    WindowFocusGained { timestamp: EventTimestamp },

    /// OS window lost focus.
    WindowFocusLost { timestamp: EventTimestamp },

    /// One or more files were dropped onto the window from outside the
    /// app (e.g. dragged from Finder / Explorer).
    ///
    /// `position` is the window-local cursor position at the time of
    /// the drop. Routed via the standard event walk so the deepest
    /// `.on_drop` handler wins, just like a click.
    FileDropped {
        /// File path that was dropped.
        path: std::path::PathBuf,
        /// Window-local cursor position when the drop occurred.
        x: f32,
        /// Window-local cursor position when the drop occurred.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },
}

impl InputEvent {
    /// Get the position of a positional event.
    ///
    /// Returns `Some((x, y))` for positional events.
    /// Returns `None` for non-positional events.
    #[inline]
    pub fn position(&self) -> Option<(f32, f32)> {
        match self {
            Self::MouseMoved { x, y, .. }
            | Self::MouseButton { x, y, .. }
            | Self::PointerEntered { x, y, .. }
            | Self::FileDropped { x, y, .. } => Some((*x, *y)),
            _ => None,
        }
    }

    /// Get the timestamp of this event.
    ///
    /// All events have timestamps.
    #[inline]
    pub fn timestamp(&self) -> EventTimestamp {
        match self {
            Self::MouseMoved { timestamp, .. }
            | Self::MouseButton { timestamp, .. }
            | Self::PointerEntered { timestamp, .. }
            | Self::WindowPointerEntered { timestamp }
            | Self::MouseLeft { timestamp }
            | Self::PointerCaptureLost { timestamp }
            | Self::Keyboard { timestamp, .. }
            | Self::ImeComposition { timestamp, .. }
            | Self::ImeCommit { timestamp, .. }
            | Self::ImeEnabled { timestamp }
            | Self::ImeDisabled { timestamp }
            | Self::FocusGained { timestamp, .. }
            | Self::FocusVisibilityChanged { timestamp, .. }
            | Self::FocusLost { timestamp, .. }
            | Self::WindowFocusGained { timestamp }
            | Self::WindowFocusLost { timestamp }
            | Self::FileDropped { timestamp, .. } => *timestamp,
        }
    }

    /// Check if this is a pointer event (mouse-related).
    ///
    /// Pointer events include MouseMoved, MouseButton, PointerEntered,
    /// WindowPointerEntered, and MouseLeft. Discrete wheel samples are
    /// [`PointerSignalEvent`]s; stateful trackpad pan/pinch transactions are
    /// [`PointerGestureEvent`]s.
    #[inline]
    pub fn is_pointer_event(&self) -> bool {
        matches!(
            self,
            Self::MouseMoved { .. }
                | Self::MouseButton { .. }
                | Self::PointerEntered { .. }
                | Self::WindowPointerEntered { .. }
                | Self::MouseLeft { .. }
                | Self::PointerCaptureLost { .. }
        )
    }

    /// Check if this is a keyboard event.
    #[inline]
    pub fn is_keyboard_event(&self) -> bool {
        matches!(
            self,
            Self::Keyboard { .. }
                | Self::ImeComposition { .. }
                | Self::ImeCommit { .. }
                | Self::ImeEnabled { .. }
                | Self::ImeDisabled { .. }
        )
    }

    /// Get the keyboard event if this is a keyboard event.
    #[inline]
    pub fn keyboard_event(&self) -> Option<&KeyboardEvent> {
        match self {
            Self::Keyboard { event, .. } => Some(event),
            _ => None,
        }
    }

    /// Check if this is a focus event.
    #[inline]
    pub fn is_focus_event(&self) -> bool {
        matches!(
            self,
            Self::FocusGained { .. } | Self::FocusVisibilityChanged { .. } | Self::FocusLost { .. }
        )
    }

    /// Check if this is an OS window focus event.
    #[inline]
    pub fn is_window_focus_event(&self) -> bool {
        matches!(
            self,
            Self::WindowFocusGained { .. } | Self::WindowFocusLost { .. }
        )
    }
}

/// Pointer-signal events: stateless, discrete samples from wheel or
/// precision-scroll hardware.
///
/// Routed through KUI's deepest-to-root signal walk
/// (`on_pointer_signal`), bypassing the gesture arena and pointer
/// capture. See ADR-015 for the rationale and contract.
///
/// Kept as an enum rather than a struct so future discrete-signal
/// variants (e.g. a single pinch tick from a hypothetical input
/// source) can be added without a breaking-change pass.
#[derive(Debug, Clone)]
pub enum PointerSignalEvent {
    /// Discrete wheel or phase-less precision-scroll sample.
    Scroll {
        delta: ScrollDelta,
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    },
}

impl PointerSignalEvent {
    /// Window-space cursor position at the time of this signal event.
    #[inline]
    pub fn position(&self) -> (f32, f32) {
        match self {
            Self::Scroll { x, y, .. } => (*x, *y),
        }
    }

    /// Timestamp this signal event was observed at the event loop.
    #[inline]
    pub fn timestamp(&self) -> EventTimestamp {
        match self {
            Self::Scroll { timestamp, .. } => *timestamp,
        }
    }
}

/// Stateful pointer gesture: continuous trackpad pan/zoom with an
/// explicit start / update / end-or-cancel lifecycle.
///
/// Modeled on Flutter's `PointerPanZoom*` events. Unlike
/// [`PointerSignalEvent`] (which delivers discrete scroll samples), a
/// gesture latches to its initial target at
/// [`Self::PanZoomStart`]: the dispatcher caches the target path on
/// start, reuses it for every [`Self::PanZoomUpdate`] regardless of
/// the cursor's current position, and clears the latch on
/// [`Self::PanZoomEnd`] or [`Self::PanZoomCancel`]. A two-finger swipe that
/// begins on the chart keeps delivering updates to the chart even if the
/// cursor crosses into a sibling widget mid-gesture. See ADR-015.
#[derive(Debug, Clone)]
pub enum PointerGestureEvent {
    /// Gesture began at the given cursor position. The dispatcher
    /// hit-tests this position once and caches the resulting target
    /// path; later `PanZoomUpdate`s and the terminal `PanZoomEnd` or
    /// `PanZoomCancel` reuse the cached path without consulting the cursor
    /// position again.
    PanZoomStart {
        /// Window-space cursor x at gesture start.
        x: f32,
        /// Window-space cursor y at gesture start.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },

    /// Incremental pan and/or zoom delta. Routed to the cached gesture
    /// target — `x`/`y` reflect the OS's reported cursor position at
    /// the time of the update, but the dispatcher does NOT re-hit-test
    /// against them.
    PanZoomUpdate {
        /// Pan delta in logical pixels (positive = right, down).
        pan_delta: (f32, f32),
        /// Multiplicative scale delta around the cursor focal point.
        /// `0.0` means no zoom change for this update. Positive values
        /// represent magnification (zoom-in); negative values represent
        /// minification (zoom-out). Most platforms only emit pan deltas
        /// on a two-finger swipe and reserve scale for the dedicated
        /// pinch event; the field is plumbed through unconditionally so
        /// future platforms that combine the two on a single gesture
        /// channel do not need a schema change.
        scale_delta: f32,
        /// Window-space cursor x at the time of this update.
        x: f32,
        /// Window-space cursor y at the time of this update.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },

    /// Gesture finished. The dispatcher routes one final event to the
    /// cached gesture target and then clears the latch so a subsequent
    /// gesture re-hit-tests at its own start position.
    PanZoomEnd {
        /// Window-space cursor x at gesture end.
        x: f32,
        /// Window-space cursor y at gesture end.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },

    /// Gesture was aborted by the platform or framework. The dispatcher
    /// routes one final cancellation to the cached gesture target and then
    /// clears the latch. Unlike [`Self::PanZoomEnd`], consumers must discard
    /// accumulated velocity and must not launch momentum.
    PanZoomCancel {
        /// Last known window-space cursor x.
        x: f32,
        /// Last known window-space cursor y.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },
}

/// Lifecycle phase of a [`PointerGestureEvent`].
///
/// Each variant of [`PointerGestureEvent`] maps one-to-one onto a
/// discriminant here so handlers and tests can match on the phase
/// without re-destructuring the event payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerGesturePhase {
    /// Gesture began — corresponds to [`PointerGestureEvent::PanZoomStart`].
    Start,
    /// Gesture is in progress — corresponds to
    /// [`PointerGestureEvent::PanZoomUpdate`].
    Update,
    /// Gesture ended — corresponds to [`PointerGestureEvent::PanZoomEnd`].
    End,
    /// Gesture was aborted — corresponds to
    /// [`PointerGestureEvent::PanZoomCancel`].
    Cancel,
}

impl PointerGestureEvent {
    /// Lifecycle phase discriminant for this gesture event.
    #[inline]
    pub fn phase(&self) -> PointerGesturePhase {
        match self {
            Self::PanZoomStart { .. } => PointerGesturePhase::Start,
            Self::PanZoomUpdate { .. } => PointerGesturePhase::Update,
            Self::PanZoomEnd { .. } => PointerGesturePhase::End,
            Self::PanZoomCancel { .. } => PointerGesturePhase::Cancel,
        }
    }

    /// Window-space cursor position carried by this event. For
    /// `PanZoomUpdate` this is the OS-reported cursor position at the
    /// time of the update; the dispatcher does NOT re-hit-test against
    /// it.
    #[inline]
    pub fn position(&self) -> (f32, f32) {
        match self {
            Self::PanZoomStart { x, y, .. }
            | Self::PanZoomUpdate { x, y, .. }
            | Self::PanZoomEnd { x, y, .. }
            | Self::PanZoomCancel { x, y, .. } => (*x, *y),
        }
    }

    /// Timestamp this gesture event was observed at the event loop.
    #[inline]
    pub fn timestamp(&self) -> EventTimestamp {
        match self {
            Self::PanZoomStart { timestamp, .. }
            | Self::PanZoomUpdate { timestamp, .. }
            | Self::PanZoomEnd { timestamp, .. }
            | Self::PanZoomCancel { timestamp, .. } => *timestamp,
        }
    }
}

#[cfg(test)]
mod from_os_tests {
    use std::time::Duration;

    use super::EventTimestamp;

    #[test]
    fn now_is_both_the_event_time_and_the_receive_time() {
        let stamped = EventTimestamp::now();
        assert_eq!(stamped.instant, stamped.received);
    }

    #[test]
    fn from_os_keeps_the_os_instant_and_the_receipt_and_takes_a_new_tick() {
        // `now` pins the FrameTimings epoch (metrics), so `base` and
        // everything after it are at or after the epoch.
        let base = EventTimestamp::now();
        let at = base.instant + Duration::from_millis(1);
        let received = at + Duration::from_micros(700);
        let stamped = EventTimestamp::from_os(at, received);
        assert_eq!(stamped.instant, at);
        assert_eq!(stamped.received, received);
        assert!(
            stamped.tick > base.tick,
            "ticks stay unique and in call order"
        );
    }

    #[cfg(feature = "metrics")]
    #[test]
    fn from_os_never_precedes_the_timing_epoch() {
        let epoch = kui_frame::timings::timing_epoch();
        let early = epoch.checked_sub(Duration::from_millis(5)).unwrap_or(epoch);
        let stamped = EventTimestamp::from_os(early, early);
        assert_eq!(stamped.instant, epoch);
        assert_eq!(stamped.received, early, "the receipt is kept as given");
    }
}
