//! Centralized interaction state management.
//!
//! [`InteractionState`] is the per-window owner of hover, element focus,
//! pointer capture, cursor state, and active [`PointerSession`] ownership.
//! [`crate::view_host::ViewContainer`] updates it while routing input; see
//! [`crate::gesture`] for the separate press recognizer that classifies raw
//! input into tap, press, drag, and long-press gestures.
//!
//! # Current Usage
//!
//! `ViewContainer` uses this state to centralize topmost hover transitions,
//! focus routing, capture, cursor resolution, and session lifetime. Stable
//! [`ElementId`] identity lets all of those channels re-resolve their owner
//! after reconciliation instead of retaining positional tree paths.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::input::CursorStyle;
use crate::layout::Point;

thread_local! {
    /// Framework-set "adopt me as your id" slot consumed by
    /// [`ElementId::new`] when called from inside a `View::build`.
    ///
    /// `<V: View as AnyView>::build_any` writes `Some(pending)` here
    /// before invoking `View::build`, and restores the previous value
    /// after. The first `ElementId::new()` call inside the build —
    /// typically the element constructor's `id:` field — consumes the
    /// slot via [`Cell::take`], so the resulting element id matches the
    /// id the framework had already wired into `current_element_id`,
    /// dirty-mark routing, and reactive subscriptions. Subsequent calls
    /// inside the same build fall through to a fresh atomic id, and
    /// any calls outside a build allocate fresh.
    static PENDING_BUILD_ID: Cell<Option<ElementId>> = const { Cell::new(None) };
}

mod focus;
mod hover;
mod session;

pub(crate) use focus::OverlayFocusRestore;
pub use focus::{
    FocusBehavior, FocusChange, FocusDirection, FocusDomain, FocusIndicatorPolicy, FocusManager,
    FocusRestorePolicy, FocusedElement,
};
pub use hover::{HoverEnter, HoverPath, HoverTracker, HoverTransition};
#[cfg(any(test, feature = "testing"))]
pub use session::SessionRequestTestHarness;
pub use session::{
    HolderRef, HolderResolver, PointerSession, SessionCtx, SessionEndReason, SessionHandler,
    SessionId, SessionRouting,
};
pub(crate) use session::{
    RequestedSession, SessionRequestScope, SessionRequestSink, SessionRequestWriter,
};

/// The shared counter fresh [`ElementId`]s come from. It only moves
/// forward, so ids are never recycled.
static NEXT_ELEMENT_ID: AtomicU64 = AtomicU64::new(1);

/// Unique identifier for an element in the UI tree.
///
/// ElementIds are assigned when elements are created and persist for
/// the lifetime of the element. They are used to track which element
/// has hover, focus, or capture state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ElementId(u64);

impl ElementId {
    /// Generate a new unique element ID.
    ///
    /// When called from inside a `View::build` driven by the framework's
    /// `build_any` trampoline, returns the id the framework pre-allocated
    /// for *this* element — so the element constructor's id field
    /// matches what `current_element_id`, dirty-mark routing, and
    /// reactive subscriptions were already wired to. Outside of build
    /// (or after the pending id has already been consumed by an earlier
    /// call in the same build), allocates a fresh unique id from the
    /// shared atomic counter.
    ///
    /// IDs are guaranteed to be unique within a process and are never
    /// recycled. Never-recycled is load-bearing for state cleanup:
    /// `StateStorage::remove_element` drops ALL per-id bookkeeping on
    /// unmount on the assumption that a removed id never re-enters
    /// `use_state`. Anyone changing id minting or introducing id
    /// recycling must revisit that.
    #[inline]
    pub fn new() -> Self {
        if let Some(id) = PENDING_BUILD_ID.with(Cell::take) {
            return id;
        }
        Self::next_unique()
    }

    /// Allocate a fresh unique id without consulting the pending-build
    /// slot. Used by the framework to mint the id it then publishes via
    /// [`set_pending_for_build`](Self::set_pending_for_build).
    #[inline]
    pub(crate) fn next_unique() -> Self {
        Self(NEXT_ELEMENT_ID.fetch_add(1, Ordering::Relaxed))
    }

    /// Move the shared counter forward so the next fresh id is at least
    /// `floor`. It never moves back, so ids stay unique and unrecycled.
    ///
    /// The id-keyed maps hash with a fixed hasher, so the pass at which
    /// churn regrows one depends on the id values it sees. A benchmark
    /// calls this before building its tree so that it mints the same ids,
    /// and its maps grow at the same pass, whatever ran earlier in the
    /// process.
    #[cfg(any(test, feature = "bench-internals"))]
    pub fn advance_unique_ids_to(floor: u64) {
        NEXT_ELEMENT_ID.fetch_max(floor, Ordering::Relaxed);
    }

    /// Publish `id` as the pending build id and return the previous
    /// value so callers can restore it. Framework-only.
    ///
    /// The blanket `<V: View as AnyView>::build_any` impl pushes a
    /// pre-allocated id here before invoking `View::build`, then
    /// restores the previous value after the build returns. Element
    /// constructors consume the slot transparently via [`Self::new`].
    #[inline]
    pub(crate) fn set_pending_for_build(id: Option<ElementId>) -> Option<ElementId> {
        PENDING_BUILD_ID.with(|tls| tls.replace(id))
    }

    /// Get the raw ID value.
    #[inline]
    pub const fn raw(&self) -> u64 {
        self.0
    }

    /// Reconstruct an element id from its raw value.
    ///
    /// This is intended for stable external id mapping, such as accessibility
    /// node ids. New ids should still use [`ElementId::new`].
    #[inline]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
}

impl Default for ElementId {
    fn default() -> Self {
        Self::new()
    }
}

/// Centralized interaction state tracking.
///
/// This struct maintains the global state of user interactions:
/// - Which element is currently hovered
/// - Which element has pointer capture (for drags)
/// - Which element has keyboard focus
/// - Current cursor position
///
/// # Usage
///
/// The `InteractionState` lives in `ViewContainer` and is updated
/// during event routing. When hover changes, the container synthesizes
/// `PointerEntered`/`MouseLeft` events for the affected elements.
#[derive(Debug)]
pub struct InteractionState {
    /// Currently hovered element (topmost under cursor).
    hovered: Option<ElementId>,

    /// Previously hovered element (for synthesizing MouseLeft).
    prev_hovered: Option<ElementId>,

    /// Element that has captured pointer (survives leaving bounds).
    ///
    /// When an element captures the pointer (e.g., during a drag), all
    /// subsequent pointer events are routed directly to it until capture
    /// is released, even if the cursor leaves the element's bounds.
    captured: Option<ElementId>,

    /// Element with keyboard focus.
    focused: Option<ElementId>,

    /// Whether focus is "locked" (click-to-lock mode).
    ///
    /// When true, focus doesn't follow mouse hover automatically.
    focus_locked: bool,

    /// Current cursor position (None if outside window).
    cursor_position: Option<Point>,

    /// Whether the window has OS-level focus.
    window_focused: bool,

    /// Cursor style requested by the hovered or captured element.
    requested_cursor: CursorStyle,

    /// Cursor style last applied to the OS window.
    applied_cursor: CursorStyle,

    /// Whether the current cursor must be sent to the host again even when
    /// the requested style matches the last acknowledged style.
    ///
    /// Native focus, Space, and cursor-enter boundaries can make a prior host
    /// update unobservable even though KUI already called `set_cursor()`.
    cursor_reapply_requested: bool,

    /// Cursor visibility requested by framework state.
    requested_cursor_visible: bool,

    /// Cursor visibility last applied to the OS window.
    applied_cursor_visible: bool,

    /// Set whenever something changes that may invalidate the resolved cursor
    /// (hover path, capture, scroll offset, layout, OS focus boundary).
    /// Drained by `take_cursor_dirty()` to gate redundant per-move walks.
    cursor_dirty: bool,

    /// Position the cursor was last resolved at, in window coordinates.
    /// Used to skip the per-move element-tree walk when neither the position
    /// nor the dirty flag has changed.
    last_resolved_cursor_position: Option<Point>,

    /// Active gesture session, if any.
    ///
    /// Sessions are host-managed interaction lifetimes. Exclusive sessions
    /// own positional routing ahead of the gesture arena; cooperative sessions
    /// run after gesture recognition and may coexist with element capture.
    /// Both survive element reconciliation and can pin the cursor through
    /// `session.cursor_lock`.
    ///
    /// A single field matches the current mouse-only input model. Supporting
    /// concurrent pointers requires storage keyed by `PointerId`.
    current_session: Option<PointerSession>,

    /// OS-level pointer grab requested by framework state.
    ///
    /// Set to `true` while a [`PointerSession`] is active so the cursor
    /// stays confined to the window for the duration of a drag, then
    /// `false` when the session ends. The window task drains changes via
    /// [`Self::pointer_grab_changed`] →
    /// `winit::Window::set_cursor_grab(...)` →
    /// [`Self::acknowledge_pointer_grab_change`].
    requested_pointer_grab: bool,

    /// Last OS-level pointer grab value applied by the window host.
    applied_pointer_grab: bool,
}

impl Default for InteractionState {
    fn default() -> Self {
        Self {
            hovered: None,
            prev_hovered: None,
            captured: None,
            focused: None,
            focus_locked: false,
            cursor_position: None,
            // Default focused: `ViewContainer` drops all keyboard while this is
            // false, so a window created already-focused (which therefore never
            // receives an explicit winit `Focused(true)`) would be permanently
            // keyboard-dead. Focus loss is always reported explicitly.
            window_focused: true,
            requested_cursor: CursorStyle::Default,
            applied_cursor: CursorStyle::Default,
            cursor_reapply_requested: false,
            requested_cursor_visible: true,
            applied_cursor_visible: true,
            cursor_dirty: false,
            last_resolved_cursor_position: None,
            current_session: None,
            requested_pointer_grab: false,
            applied_pointer_grab: false,
        }
    }
}

impl InteractionState {
    /// Create a new interaction state.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Get the currently hovered element.
    #[inline]
    pub fn hovered(&self) -> Option<ElementId> {
        self.hovered
    }

    /// Get the previously hovered element.
    #[inline]
    pub fn prev_hovered(&self) -> Option<ElementId> {
        self.prev_hovered
    }

    /// Get the element with pointer capture.
    #[inline]
    pub fn captured(&self) -> Option<ElementId> {
        self.captured
    }

    /// Get the focused element.
    #[inline]
    pub fn focused(&self) -> Option<ElementId> {
        self.focused
    }

    /// Check if focus is locked.
    #[inline]
    pub fn is_focus_locked(&self) -> bool {
        self.focus_locked
    }

    /// Get the current cursor position.
    #[inline]
    pub fn cursor_position(&self) -> Option<Point> {
        self.cursor_position
    }

    /// Check if the window has OS-level focus.
    #[inline]
    pub fn is_window_focused(&self) -> bool {
        self.window_focused
    }

    /// Update the cursor position.
    #[inline]
    pub fn set_cursor_position(&mut self, position: Option<Point>) {
        self.cursor_position = position;
    }

    /// Update the hovered element.
    ///
    /// Returns `true` if the hover changed.
    ///
    /// # Arguments
    ///
    /// * `new_hovered` - The element now under the cursor, or `None`
    pub fn set_hovered(&mut self, new_hovered: Option<ElementId>) -> bool {
        if self.hovered != new_hovered {
            self.prev_hovered = self.hovered;
            self.hovered = new_hovered;
            true
        } else {
            false
        }
    }

    /// Clear hover state (e.g., when mouse leaves window).
    #[inline]
    pub fn clear_hover(&mut self) {
        self.prev_hovered = self.hovered;
        self.hovered = None;
    }

    /// Request pointer capture for an element.
    ///
    /// While captured, all pointer events are routed to this element
    /// regardless of cursor position.
    ///
    /// Always marks the cursor dirty: capture changes the cursor priority
    /// (capture > hover), so the resolved cursor for a stationary pointer
    /// can flip on transition.
    #[inline]
    pub fn request_capture(&mut self, id: ElementId) {
        self.captured = Some(id);
        self.cursor_dirty = true;
    }

    /// Release pointer capture.
    ///
    /// Marks the cursor dirty for the same reason as `request_capture`.
    #[inline]
    pub fn release_capture(&mut self) {
        self.captured = None;
        self.cursor_dirty = true;
    }

    /// Set keyboard focus to an element.
    #[inline]
    pub fn set_focus(&mut self, id: Option<ElementId>) {
        self.focused = id;
    }

    /// Lock focus (prevents focus-follows-mouse).
    #[inline]
    pub fn lock_focus(&mut self) {
        self.focus_locked = true;
    }

    /// Unlock focus (allows focus-follows-mouse).
    #[inline]
    pub fn unlock_focus(&mut self) {
        self.focus_locked = false;
    }

    /// Update window focus state.
    #[inline]
    pub fn set_window_focused(&mut self, focused: bool) {
        self.window_focused = focused;

        // Clear hover when window loses focus
        if !focused {
            self.clear_hover();
        }
    }

    /// Clear the prev_hovered after synthesizing MouseLeft.
    ///
    /// Called after the container has sent MouseLeft to the prev_hovered element.
    #[inline]
    pub fn clear_prev_hovered(&mut self) {
        self.prev_hovered = None;
    }

    /// Check if an element is the hovered element.
    #[inline]
    pub fn is_hovered(&self, id: ElementId) -> bool {
        self.hovered == Some(id)
    }

    /// Check if an element has capture.
    #[inline]
    pub fn has_capture(&self, id: ElementId) -> bool {
        self.captured == Some(id)
    }

    /// Check if an element is focused.
    #[inline]
    pub fn is_focused(&self, id: ElementId) -> bool {
        self.focused == Some(id)
    }

    // ========================================================================
    // Cursor style management
    // ========================================================================
    //
    // Cursor application is **deferred to a host-side check**, not pushed to
    // the OS synchronously inside `set_cursor`. This is intentional:
    //
    // - High-frequency pointer movement can resolve the same cursor more
    //   than once before the window task drains it. Tracking requested vs.
    //   applied state keeps duplicate resolutions cheap without swallowing
    //   the pending OS update.
    // - Rebuild/layout can refresh the requested cursor for a stationary
    //   pointer, then the window task applies the change once.
    //
    // The window task drains changes with `cursor_changed()` →
    // `window.set_cursor(...)` → `acknowledge_cursor_change()`.

    /// Set the current cursor style.
    ///
    /// Call this when the mouse moves or hover changes to update the cursor.
    /// Use `cursor_changed()` to check if the cursor actually changed.
    #[inline]
    pub fn set_cursor(&mut self, style: CursorStyle) {
        self.requested_cursor = style;
    }

    /// Request that the host applies the current cursor style again.
    ///
    /// Use this at native host boundaries where the OS may have discarded or
    /// ignored a previous cursor update even though the logical cursor style
    /// did not change.
    #[inline]
    pub fn request_cursor_reapply(&mut self) {
        self.cursor_reapply_requested = true;
    }

    /// Check if the requested cursor differs from the last applied OS cursor
    /// or if a host-boundary event requested an explicit reapply.
    ///
    /// Use this to avoid redundant `window.set_cursor()` calls.
    #[inline]
    pub fn cursor_changed(&self) -> bool {
        self.cursor_reapply_requested || self.requested_cursor != self.applied_cursor
    }

    /// Get the current cursor style.
    #[inline]
    pub fn current_cursor(&self) -> CursorStyle {
        self.requested_cursor
    }

    /// Reset cursor change tracking after applying cursor.
    ///
    /// Call this after calling `window.set_cursor()` to prevent
    /// redundant cursor updates on subsequent frames.
    #[inline]
    pub fn acknowledge_cursor_change(&mut self) {
        self.applied_cursor = self.requested_cursor;
        self.cursor_reapply_requested = false;
    }

    /// Set cursor visibility.
    ///
    /// When `false`, the cursor is hidden (useful for games, fullscreen video).
    #[inline]
    pub fn set_cursor_visible(&mut self, visible: bool) {
        self.requested_cursor_visible = visible;
    }

    /// Check if the requested cursor visibility differs from the OS state.
    #[inline]
    pub fn cursor_visibility_changed(&self) -> bool {
        self.requested_cursor_visible != self.applied_cursor_visible
    }

    /// Check if the cursor is visible.
    #[inline]
    pub fn is_cursor_visible(&self) -> bool {
        self.requested_cursor_visible
    }

    /// Reset cursor visibility change tracking after applying visibility.
    #[inline]
    pub fn acknowledge_cursor_visibility_change(&mut self) {
        self.applied_cursor_visible = self.requested_cursor_visible;
    }

    // ========================================================================
    // Cursor invalidation token
    // ========================================================================
    //
    // The token is distinct from `cursor_reapply_requested`: that flag forces
    // the host-side `set_cursor()` call even when the value is unchanged (used
    // for OS-clobber boundaries). `cursor_dirty` instead forces a *re-walk* of
    // the element tree to recompute the requested cursor — used when element
    // bounds may have moved under a stationary pointer (scroll, capture
    // begin/end, layout, etc.).

    /// Mark the cursor as needing re-resolution against the element tree.
    ///
    /// The next call to `refresh_cursor_for_current_position` (or the next
    /// `MouseMoved` at the same position) will walk the hover path even if
    /// the pointer hasn't moved.
    #[inline]
    pub fn invalidate_cursor(&mut self) {
        self.cursor_dirty = true;
    }

    /// Drain the cursor-dirty flag, returning whether it was set.
    #[inline]
    pub fn take_cursor_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.cursor_dirty, false)
    }

    /// Position the cursor was last resolved at, in window coordinates.
    #[inline]
    pub fn last_resolved_cursor_position(&self) -> Option<Point> {
        self.last_resolved_cursor_position
    }

    /// Record the position the cursor was last resolved at.
    ///
    /// Called by the resolver after walking the hover path so subsequent
    /// per-move events at the same position can skip the walk.
    #[inline]
    pub fn set_last_resolved_cursor_position(&mut self, position: Option<Point>) {
        self.last_resolved_cursor_position = position;
    }

    // ========================================================================
    // Pointer sessions
    // ========================================================================
    //
    // Every session declares Exclusive or Cooperative routing. The dispatcher
    // honors that policy while the cursor pipeline honors `session.cursor_lock`.
    // Element reconciliation — including replacement at the holder slot — does
    // not affect the session; terminal routing or explicit cancellation ends it.
    //
    // The `start_session` and `end_session` paths intentionally also mark
    // `cursor_dirty`: starting a session may flip the cursor onto a pinned
    // style, and ending one releases that pin.

    /// Install a host-owned gesture session.
    ///
    /// Framework routing must end a returned previous session with
    /// [`SessionEndReason::ExternalCancel`] before completing promotion.
    #[inline]
    pub(crate) fn start_session(&mut self, session: PointerSession) -> Option<PointerSession> {
        let previous = self.current_session.take();
        self.current_session = Some(session);
        self.cursor_dirty = true;
        // Confining the OS cursor for the duration of the gesture is
        // what closes "drag stops following the cursor outside the
        // container" on every platform — without it winit stops
        // delivering pointer moves once the cursor leaves the window.
        self.requested_pointer_grab = true;
        previous
    }

    /// Take the current session so framework routing can invoke
    /// `handler.on_end(...)` exactly once before dropping it.
    #[inline]
    pub(crate) fn end_session(&mut self) -> Option<PointerSession> {
        let session = self.current_session.take();
        if session.is_some() {
            self.cursor_dirty = true;
            self.requested_pointer_grab = false;
        }
        session
    }

    // ========================================================================
    // OS-level pointer grab
    // ========================================================================
    //
    // Mirrors the cursor-change tracking pattern: framework state writes the
    // requested value during dispatch; the window task drains it after every
    // event tick and calls `winit::Window::set_cursor_grab(...)`. Tracking
    // requested vs. applied keeps the host call deduplicated and lets tests
    // assert on the framework-side flag without a real winit window.

    /// Check if the requested grab state differs from what was last
    /// applied to the OS window.
    #[inline]
    pub fn pointer_grab_changed(&self) -> bool {
        self.requested_pointer_grab != self.applied_pointer_grab
    }

    /// Whether the framework currently wants the OS cursor confined to
    /// the window.
    #[inline]
    pub fn is_pointer_grab_active(&self) -> bool {
        self.requested_pointer_grab
    }

    /// Reset grab-change tracking after applying the new value.
    #[inline]
    pub fn acknowledge_pointer_grab_change(&mut self) {
        self.applied_pointer_grab = self.requested_pointer_grab;
    }

    /// Read-only session diagnostics for hosts and test integrations.
    /// Lifecycle mutation remains framework-internal.
    #[inline]
    pub fn current_session(&self) -> Option<&PointerSession> {
        self.current_session.as_ref()
    }

    /// Convenience: true when any session is currently active.
    #[inline]
    pub fn has_session(&self) -> bool {
        self.current_session.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_element_id_unique() {
        let id1 = ElementId::new();
        let id2 = ElementId::new();
        let id3 = ElementId::new();

        assert_ne!(id1, id2);
        assert_ne!(id2, id3);
        assert_ne!(id1, id3);
    }

    #[test]
    fn test_element_id_from_raw_round_trip() {
        let id = ElementId::new();
        assert_eq!(ElementId::from_raw(id.raw()), id);
    }

    #[test]
    fn advancing_unique_ids_skips_forward_and_never_back() {
        // Other tests mint ids concurrently, so only bounds are checked.
        let floor = ElementId::next_unique().raw() + 1_000;
        ElementId::advance_unique_ids_to(floor);
        let first = ElementId::next_unique().raw();
        assert!(first >= floor, "next id {first} is below the floor {floor}");

        ElementId::advance_unique_ids_to(1);
        let next = ElementId::next_unique().raw();
        assert!(
            next > first,
            "a lower floor moved the counter back: {next} after {first}"
        );
    }

    #[test]
    fn test_interaction_state_default() {
        let state = InteractionState::new();

        assert!(state.hovered().is_none());
        assert!(state.captured().is_none());
        assert!(state.focused().is_none());
        assert!(!state.is_focus_locked());
        assert!(state.cursor_position().is_none());
        assert!(state.is_window_focused());
    }

    /// A freshly constructed window must be able to receive keyboard input.
    ///
    /// `ViewContainer` drops every keyboard event while this flag is false, so
    /// defaulting to `false` means a window created already-focused — which
    /// therefore never receives an explicit winit `Focused(true)` — is
    /// permanently keyboard-dead with no diagnostic. Focus *loss* is always
    /// reported explicitly, so focused is the correct default.
    #[test]
    fn interaction_state_defaults_to_window_focused() {
        let state = InteractionState::default();
        assert!(
            state.is_window_focused(),
            "a new window must accept keyboard until told it lost focus"
        );
    }

    #[test]
    fn test_hover_tracking() {
        let mut state = InteractionState::new();
        let id1 = ElementId::new();
        let id2 = ElementId::new();

        // Initially no hover
        assert!(!state.is_hovered(id1));
        assert!(state.prev_hovered().is_none());

        // Set hover to id1
        assert!(state.set_hovered(Some(id1)));
        assert!(state.is_hovered(id1));
        assert!(state.prev_hovered().is_none()); // First hover, no prev

        // Change hover to id2
        assert!(state.set_hovered(Some(id2)));
        assert!(state.is_hovered(id2));
        assert!(!state.is_hovered(id1));
        assert_eq!(state.prev_hovered(), Some(id1));

        // Setting same hover returns false
        assert!(!state.set_hovered(Some(id2)));
    }

    #[test]
    fn test_capture() {
        let mut state = InteractionState::new();
        let id = ElementId::new();

        assert!(!state.has_capture(id));

        state.request_capture(id);
        assert!(state.has_capture(id));
        assert_eq!(state.captured(), Some(id));

        state.release_capture();
        assert!(!state.has_capture(id));
        assert!(state.captured().is_none());
    }

    #[test]
    fn test_focus() {
        let mut state = InteractionState::new();
        let id = ElementId::new();

        assert!(!state.is_focused(id));

        state.set_focus(Some(id));
        assert!(state.is_focused(id));

        state.lock_focus();
        assert!(state.is_focus_locked());

        state.unlock_focus();
        assert!(!state.is_focus_locked());
    }

    #[test]
    fn test_window_focus_clears_hover() {
        let mut state = InteractionState::new();
        let id = ElementId::new();

        state.set_hovered(Some(id));
        assert!(state.is_hovered(id));

        state.set_window_focused(false);
        assert!(!state.is_hovered(id));
        assert_eq!(state.prev_hovered(), Some(id));
    }

    #[test]
    fn test_cursor_position() {
        let mut state = InteractionState::new();

        assert!(state.cursor_position().is_none());

        let pos = Point::new(100.0, 200.0);
        state.set_cursor_position(Some(pos));
        assert_eq!(state.cursor_position(), Some(pos));

        state.set_cursor_position(None);
        assert!(state.cursor_position().is_none());
    }

    #[test]
    fn duplicate_cursor_request_stays_pending_until_acknowledged() {
        let mut state = InteractionState::new();

        state.set_cursor(CursorStyle::Grab);
        state.set_cursor(CursorStyle::Grab);

        assert!(state.cursor_changed());
        assert_eq!(state.current_cursor(), CursorStyle::Grab);

        state.acknowledge_cursor_change();
        assert!(!state.cursor_changed());
    }

    #[test]
    fn cursor_reapply_can_be_requested_without_style_change() {
        let mut state = InteractionState::new();

        assert_eq!(state.current_cursor(), CursorStyle::Default);
        assert!(!state.cursor_changed());

        state.request_cursor_reapply();

        assert_eq!(state.current_cursor(), CursorStyle::Default);
        assert!(state.cursor_changed());

        state.acknowledge_cursor_change();
        assert!(!state.cursor_changed());
    }

    #[test]
    fn cursor_visibility_tracks_requested_vs_applied_state() {
        let mut state = InteractionState::new();

        state.set_cursor_visible(false);

        assert!(state.cursor_visibility_changed());
        assert!(!state.is_cursor_visible());

        state.acknowledge_cursor_visibility_change();
        assert!(!state.cursor_visibility_changed());
    }

    #[test]
    fn cursor_dirty_flag_is_drained_by_take() {
        let mut state = InteractionState::new();

        assert!(!state.take_cursor_dirty());

        state.invalidate_cursor();
        assert!(state.take_cursor_dirty());
        assert!(
            !state.take_cursor_dirty(),
            "second take should observe the cleared flag",
        );
    }

    #[test]
    fn capture_transitions_invalidate_cursor() {
        let mut state = InteractionState::new();
        let id = ElementId::new();

        // Drain any default-state dirtiness so the test is meaningful.
        let _ = state.take_cursor_dirty();

        state.request_capture(id);
        assert!(
            state.take_cursor_dirty(),
            "request_capture must invalidate cursor (priority changes)",
        );

        state.release_capture();
        assert!(
            state.take_cursor_dirty(),
            "release_capture must invalidate cursor (priority returns to hover)",
        );
    }

    #[test]
    fn last_resolved_cursor_position_round_trips() {
        let mut state = InteractionState::new();

        assert!(state.last_resolved_cursor_position().is_none());

        let pos = Point::new(42.0, 84.0);
        state.set_last_resolved_cursor_position(Some(pos));
        assert_eq!(state.last_resolved_cursor_position(), Some(pos));

        state.set_last_resolved_cursor_position(None);
        assert!(state.last_resolved_cursor_position().is_none());
    }

    /// Trivial handler used to verify session lifecycle on InteractionState.
    struct NoopHandler;

    impl SessionHandler for NoopHandler {
        fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {}
        fn on_end(&mut self, _ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {}
    }

    fn dummy_session() -> PointerSession {
        use crate::gesture::PointerId;
        use crate::input::MouseButton;

        PointerSession::exclusive(
            PointerId::mouse_button(MouseButton::Left),
            ElementId::new(),
            Point::ZERO,
            Box::new(NoopHandler),
        )
    }

    #[test]
    fn start_and_end_session_round_trip() {
        let mut state = InteractionState::new();
        assert!(!state.has_session());
        assert!(state.current_session().is_none());

        let id = state.start_session(dummy_session()).is_none();
        assert!(id, "no previous session expected on first start");
        assert!(state.has_session());
        assert!(state.current_session().is_some());

        let ended = state.end_session();
        assert!(ended.is_some());
        assert!(!state.has_session());
    }

    #[test]
    fn starting_a_second_session_returns_the_first_for_cancel() {
        let mut state = InteractionState::new();
        let first = dummy_session();
        let first_id = first.id;

        state.start_session(first);
        let displaced = state.start_session(dummy_session());
        assert!(displaced.is_some());
        assert_eq!(displaced.expect("displaced session").id, first_id);
    }

    #[test]
    fn session_lifecycle_invalidates_cursor() {
        let mut state = InteractionState::new();
        let _ = state.take_cursor_dirty();

        state.start_session(dummy_session());
        assert!(
            state.take_cursor_dirty(),
            "start_session must invalidate cursor (cursor_lock priority)",
        );

        state.end_session();
        assert!(
            state.take_cursor_dirty(),
            "end_session must invalidate cursor (priority returns to hover)",
        );
    }

    #[test]
    fn end_session_without_active_session_does_not_dirty_cursor() {
        let mut state = InteractionState::new();
        let _ = state.take_cursor_dirty();

        let ended = state.end_session();
        assert!(ended.is_none());
        assert!(
            !state.take_cursor_dirty(),
            "ending without an active session is a no-op",
        );
    }

    #[test]
    fn session_lifecycle_toggles_pointer_grab_flag() {
        let mut state = InteractionState::new();
        assert!(!state.is_pointer_grab_active());
        assert!(!state.pointer_grab_changed());

        state.start_session(dummy_session());
        assert!(
            state.is_pointer_grab_active(),
            "start_session must request OS pointer grab",
        );
        assert!(
            state.pointer_grab_changed(),
            "grab transition must be visible to the window task",
        );

        state.acknowledge_pointer_grab_change();
        assert!(!state.pointer_grab_changed());

        state.end_session();
        assert!(!state.is_pointer_grab_active());
        assert!(
            state.pointer_grab_changed(),
            "end_session must request OS pointer grab release",
        );
        state.acknowledge_pointer_grab_change();
        assert!(!state.pointer_grab_changed());
    }

    #[test]
    fn end_session_without_active_session_does_not_request_grab_release() {
        let mut state = InteractionState::new();
        assert!(!state.pointer_grab_changed());

        let ended = state.end_session();
        assert!(ended.is_none());
        assert!(
            !state.pointer_grab_changed(),
            "ending without an active session is a no-op for grab tracking",
        );
    }
}
