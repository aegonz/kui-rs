//! Reactive focus state for focusable primitives.
//!
//! Inspired by SwiftUI's `@FocusState` and Compose's `FocusRequester`. Use
//! [`FocusState`] when a view needs to **observe** another element's focus
//! state, **drive** focus programmatically, or both.
//!
//! ```ignore
//! let focus = FocusState::new();
//!
//! // Pass to a focusable primitive.
//! TextField::new(value).focus_state(focus.clone())
//!
//! // Read inside a view; subscribes only the reading scope.
//! let is_focused = reactive.read(&focus);
//!
//! // Drive focus from anywhere.
//! Button::text("Focus").on_click(move || focus.request_focus());
//! ```
//!
//! ## Why not `Binding<bool>`?
//!
//! The framework writes to focus state on every focus transition (gain, loss,
//! programmatic move). [`Binding<T>`](crate::state::Binding) marks the state's
//! **owning element** dirty on every write — which, for a binding created in a
//! route or scene, means the entire subtree rebuilds whenever the user simply
//! tabs into a field. `FocusState` uses [`Observable`] subscription tracking,
//! so framework writes only invalidate views that explicitly observed the
//! state through a transactional reactive read. The scope that *created* the
//! `FocusState` is not implicitly subscribed.

use crate::interaction::ElementId;
use crate::reactive::dependency::{
    DependencyKey, DependencyLease, DependencySource, SubscriberTarget,
};
use crate::state::Observable;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Process-wide, monotonically increasing count of programmatic focus
/// requests ([`FocusState::request_focus`] / [`FocusState::request_blur`])
/// ever issued. The view host compares this generation against the value
/// it last observed to decide whether its stable-tree
/// `apply_pending_focus_requests` walk can be skipped (audit G8) —
/// the same census shape as `component::retained`'s live counter, but
/// monotonic so no decrement (and no leak on drop) is ever needed. A
/// request landing mid-walk bumps the generation past the host's claimed
/// value, so the next stable-tree rebuild or layout pass walks again;
/// requests are never stranded.
static FOCUS_REQUEST_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Read the current focus-request generation. See
/// [`FOCUS_REQUEST_GENERATION`].
#[inline]
pub(crate) fn focus_request_generation() -> u64 {
    FOCUS_REQUEST_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

#[inline]
fn bump_focus_request_generation() {
    FOCUS_REQUEST_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
    #[cfg(test)]
    THREAD_FOCUS_REQUEST_GENERATION.with(|generation| generation.set(generation.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// The focus requests issued on this thread: the census a test
    /// container gates on once scoped to its thread
    /// (`ViewContainer::scope_focus_censuses_to_thread`), so that no
    /// other test's request can open its gate.
    static THREAD_FOCUS_REQUEST_GENERATION: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

/// Read the calling thread's focus-request generation. See
/// [`THREAD_FOCUS_REQUEST_GENERATION`].
#[cfg(test)]
pub(crate) fn thread_focus_request_generation() -> u64 {
    THREAD_FOCUS_REQUEST_GENERATION.with(std::cell::Cell::get)
}

/// Record a programmatic focus-request arm made OUTSIDE [`FocusState`].
///
/// Covers requests held in plain element fields and surfaced through
/// [`Focusable::pending_focus_request`](crate::component::Focusable::pending_focus_request).
///
/// The host's stable-tree request scan is census-gated (audit G8): it
/// only walks the tree when the process-wide request generation moved
/// since the host's last claim. [`FocusState::request_focus`] /
/// [`FocusState::request_blur`] bump the generation internally; every
/// other arm site MUST call this function after making the request
/// observable, or the scan provably-skips the frame and the request is
/// never applied. Debug builds verify the contract: a skipped scan that
/// would have found a pending request panics at the gate.
///
/// Call it AFTER the request is visible to
/// [`pending_focus_request`](crate::component::Focusable::pending_focus_request)
/// (same ordering rule as [`FocusState::request_focus`]): the host
/// claims the generation before walking, so bumping after the write
/// guarantees the host either sees the request in its walk or sees the
/// newer generation on the next pass.
pub fn notify_focus_request_armed() {
    bump_focus_request_generation();
}

/// Programmatic focus request, drained by the host on its next stable-tree
/// rebuild or layout pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusRequest {
    /// Acquire keyboard focus on the next stable-tree frame.
    Focus,
    /// Release keyboard focus on the next stable-tree frame (only if focused).
    Blur,
}

/// Joint state carried by a single `Observable` so framework writes,
/// programmatic requests, and observation all share one subscriber set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct FocusInner {
    focused: bool,
    pending: Option<FocusRequest>,
    /// Opt-in: when this element is focused and a press lands outside
    /// its own bounds (and any associated focus regions in later
    /// phases), the framework clears focus. Replaces the manual
    /// `.on_dismiss → request_blur` bridging that consumers historically
    /// wired through overlay barriers.
    blur_on_outside_press: bool,
}

/// A reactive view of an element's focus state.
///
/// See the [module docs](self) for usage and the rationale for using this
/// instead of `Binding<bool>`.
#[derive(Clone)]
pub struct FocusState {
    inner: Observable<FocusInner>,
    /// Routing metadata is deliberately outside the reactive focus value.
    /// Registering or clearing an owner must not notify focus subscribers.
    bound_element_id: Arc<AtomicU64>,
}

impl Default for FocusState {
    fn default() -> Self {
        Self {
            inner: Observable::new(FocusInner::default()),
            bound_element_id: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl FocusState {
    /// Create a new `FocusState`, initially unfocused with no pending request.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a `FocusState` with a specific initial focus value. Useful for
    /// tests and seeding default state at construction time. The framework
    /// updates this on real focus transitions just like a freshly-created
    /// state.
    #[must_use]
    pub fn with_value(focused: bool) -> Self {
        let inner = Observable::new(FocusInner {
            focused,
            pending: None,
            blur_on_outside_press: false,
        });
        Self {
            inner,
            bound_element_id: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Read the current focus state without subscribing.
    #[inline]
    #[must_use]
    pub fn is_focused(&self) -> bool {
        self.inner.peek().focused
    }

    /// Request that the bound element acquire keyboard focus on the next
    /// stable-tree frame. Requests that need new geometry are applied after
    /// layout; requests against an unchanged retained tree can be applied
    /// immediately after rebuild. A second call before the first is processed
    /// overwrites it.
    pub fn request_focus(&self) {
        self.inner.update(|f| f.pending = Some(FocusRequest::Focus));
        // After the request is visible (audit G8): the host claims the
        // generation BEFORE walking, so bumping after the write means a
        // host that already claimed this generation cannot have missed
        // the request — it either sees the request in its walk or sees
        // the newer generation on the next pass.
        bump_focus_request_generation();
    }

    /// Request that the bound element release keyboard focus on the next
    /// stable-tree frame. Only acts when the element is currently focused.
    pub fn request_blur(&self) {
        self.inner.update(|f| f.pending = Some(FocusRequest::Blur));
        bump_focus_request_generation();
    }

    /// Opt the bound element into framework-driven blur on outside press.
    ///
    /// While the bound element is focused, any pointer press that lands
    /// outside its own bounds (and, in later phases, outside any
    /// associated overlay regions registered via `focus_region_of`) will
    /// clear focus instead of preserving it. This is the framework
    /// primitive that replaces ad-hoc bridging through an overlay
    /// barrier's `on_dismiss` callback to drive blur.
    ///
    /// The default kui policy (matching DOM, AppKit, SwiftUI, etc.) is
    /// that a press on a non-focusable hit *preserves* focus. This
    /// method opts a specific focusable into a different rule — closer
    /// to Flutter's `EditableText.onTapOutside`.
    ///
    /// Idempotent: calling more than once has no additional effect.
    pub fn blur_on_outside_press(&self) {
        if self.inner.peek().blur_on_outside_press {
            return;
        }
        self.inner.update(|f| f.blur_on_outside_press = true);
    }

    /// Internal: read the outside-press blur opt-in flag without
    /// subscribing. Consulted by focusable elements during their
    /// `wants_outside_press_blur()` reporting so the framework's press
    /// dispatch can decide whether to blur on outside presses.
    #[must_use]
    pub(crate) fn outside_press_blur_enabled(&self) -> bool {
        self.inner.peek().blur_on_outside_press
    }

    /// Element id of the focusable currently bound to this state.
    /// Populated by the focusable in its `build` pass; `None` until
    /// the first focusable element has registered itself. Used by
    /// attached overlay routes (`Popup::attaches_focus`) to resolve
    /// the focus region's owner without threading element ids
    /// manually through the view hierarchy.
    #[inline]
    #[must_use]
    pub fn bound_element_id(&self) -> Option<ElementId> {
        let raw = self.bound_element_id.load(Ordering::Acquire);
        (raw != 0).then(|| ElementId::from_raw(raw))
    }

    /// Internal: focusable elements call this in their `build` to
    /// associate themselves with the focus state. Idempotent —
    /// repeated calls with the same id avoid spurious subscriber
    /// notifications.
    pub(crate) fn set_bound_element_id(&self, id: ElementId) {
        self.bound_element_id.store(id.raw(), Ordering::Release);
    }

    /// Clear the binding only if it still belongs to `id`. A stale element
    /// unmounting after the same state was rebound to a newer element must not
    /// erase the newer route.
    pub(crate) fn clear_bound_element_id(&self, id: ElementId) {
        let _ = self.bound_element_id.compare_exchange(
            id.raw(),
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Internal: framework reflects the actual focus state.
    pub(crate) fn set_focused(&self, focused: bool) {
        // No-op fast path keeps `set`-style dedup semantics: reflecting an
        // unchanged focus value must not notify subscribers (no redraw).
        if self.inner.peek().focused == focused {
            return;
        }
        // Atomic read-modify-write: `update` holds the value write lock
        // across the closure and mutates only `focused`, so a
        // `request_focus`/`request_blur` landing concurrently from another
        // thread can never be overwritten with a stale `pending`. (The
        // previous peek-then-set rebuilt the whole struct from a stale
        // snapshot, silently erasing concurrent requests.)
        self.inner.update(|f| f.focused = focused);
    }

    /// Internal: read the pending request without draining it.
    pub(crate) fn peek_request(&self) -> Option<FocusRequest> {
        self.inner.peek().pending
    }

    /// Internal: atomically claim the pending programmatic request —
    /// return it and clear it in one step. The host drains through this
    /// so the request it applies is exactly the request it cleared: a
    /// `request_focus()` landing concurrently is either claimed here (in
    /// its newest form) or stays pending for the next drain pass — never
    /// erased unapplied. (The previous host seam peeked and cleared as
    /// separate calls; a request landing in between was silently lost.)
    pub(crate) fn take_request(&self) -> Option<FocusRequest> {
        // Fast path: nothing pending — no write, no subscriber notify. A
        // request landing after this peek stays pending for the next
        // drain pass.
        self.inner.peek().pending?;
        let mut taken = None;
        // Atomic claim: `update` holds the value write lock across the
        // closure, so the take observes whatever is CURRENT at claim
        // time. Notify semantics match the old clear path (subscribers
        // are notified of the struct change); if the request emptied
        // between the peek above and this claim, the notify is spurious
        // but harmless.
        self.inner.update(|f| taken = f.pending.take());
        taken
    }

    /// Returns true if `self` and `other` refer to the same underlying
    /// state (cloned from the same source).
    #[must_use]
    pub fn shares_state(&self, other: &Self) -> bool {
        Observable::ptr_eq(&self.inner, &other.inner)
    }

    /// Number of subscribers currently watching this focus state. For
    /// debugging and tests.
    #[inline]
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        self.inner.subscriber_count()
    }
}

impl DependencySource for FocusState {
    type Output = bool;

    #[inline]
    fn dependency_key(&self) -> DependencyKey {
        DependencySource::dependency_key(&self.inner)
    }

    #[inline]
    fn snapshot(&self) -> Self::Output {
        self.inner.peek().focused
    }

    #[inline]
    fn subscribe_dependency_and_snapshot(
        &self,
        target: SubscriberTarget,
    ) -> (Self::Output, DependencyLease) {
        let (snapshot, lease) =
            DependencySource::subscribe_dependency_and_snapshot(&self.inner, target);
        (snapshot.focused, lease)
    }
}

impl std::fmt::Debug for FocusState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snapshot = self.inner.peek();
        f.debug_struct("FocusState")
            .field("focused", &snapshot.focused)
            .field("pending_request", &snapshot.pending)
            .field("bound_element_id", &self.bound_element_id())
            .field("subscribers", &self.inner.subscriber_count())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::component::DirtyKind;
    use crate::reactive::DirtyRegistry;
    use crate::reactive::dependency::SubscriberTarget;

    #[test]
    fn new_focus_state_is_unfocused() {
        let focus = FocusState::new();
        assert!(!focus.is_focused());
        assert_eq!(focus.subscriber_count(), 0);
        assert_eq!(focus.peek_request(), None);
    }

    #[test]
    fn set_focused_only_dirties_subscribers() {
        let registry = Arc::new(DirtyRegistry::new());
        let subscriber = ElementId::new();
        let bystander = ElementId::new();

        let focus = FocusState::new();
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&registry), DirtyKind::Rebuild);
        let (_snapshot, _lease) = focus.subscribe_dependency_and_snapshot(target);

        focus.set_focused(true);

        assert!(registry.is_dirty(subscriber));
        assert!(!registry.is_dirty(bystander));
    }

    #[test]
    fn bound_element_metadata_never_notifies_focus_subscribers() {
        let registry = Arc::new(DirtyRegistry::new());
        let subscriber = ElementId::new();
        let bound = ElementId::new();
        let focus = FocusState::new();
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&registry), DirtyKind::Rebuild);
        let (_snapshot, _lease) = focus.subscribe_dependency_and_snapshot(target);

        focus.set_bound_element_id(bound);
        assert_eq!(focus.bound_element_id(), Some(bound));
        assert!(!registry.has_dirty());

        focus.clear_bound_element_id(bound);
        assert_eq!(focus.bound_element_id(), None);
        assert!(!registry.has_dirty());
    }

    #[test]
    fn stale_owner_cannot_clear_a_newer_bound_element() {
        let focus = FocusState::new();
        let old = ElementId::new();
        let replacement = ElementId::new();
        focus.set_bound_element_id(old);
        focus.set_bound_element_id(replacement);

        focus.clear_bound_element_id(old);

        assert_eq!(focus.bound_element_id(), Some(replacement));
        focus.clear_bound_element_id(replacement);
        assert_eq!(focus.bound_element_id(), None);
    }

    #[test]
    fn dependency_read_returns_value_and_subscribes_exact_element() {
        let registry = Arc::new(DirtyRegistry::new());
        let subscriber = ElementId::new();

        let focus = FocusState::with_value(true);
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&registry), DirtyKind::Rebuild);
        let (snapshot, _lease) = focus.subscribe_dependency_and_snapshot(target);
        assert!(snapshot, "reads the current value");

        focus.set_focused(false);
        assert!(
            registry.is_dirty(subscriber),
            "focus transition dirties the watching element"
        );
    }

    #[test]
    fn request_focus_records_pending() {
        let focus = FocusState::new();
        focus.request_focus();
        assert_eq!(focus.peek_request(), Some(FocusRequest::Focus));
        assert_eq!(focus.take_request(), Some(FocusRequest::Focus));
        assert_eq!(focus.peek_request(), None);
        assert_eq!(focus.take_request(), None, "second take finds nothing");
    }

    #[test]
    fn request_blur_records_pending() {
        let focus = FocusState::new();
        focus.request_blur();
        assert_eq!(focus.peek_request(), Some(FocusRequest::Blur));
    }

    #[test]
    fn last_request_wins() {
        let focus = FocusState::new();
        focus.request_focus();
        focus.request_blur();
        assert_eq!(focus.peek_request(), Some(FocusRequest::Blur));
    }

    #[test]
    fn concurrent_request_focus_survives_set_focused() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // request_focus() from an async task racing the framework's
        // set_focused() reflection must never be erased — the post-layout
        // drain has to observe it, or the programmatic focus move silently
        // vanishes (non-self-healing). The requester busy-waits on an
        // atomic flag so both threads resume within nanoseconds; the main
        // thread then delays by a per-iteration swept offset so
        // set_focused's read-modify-write window scans across the
        // request's landing point.
        for iteration in 0..4000 {
            let focus = FocusState::new();
            let go = Arc::new(AtomicBool::new(false));
            let requester = {
                let focus = focus.clone();
                let go = Arc::clone(&go);
                std::thread::spawn(move || {
                    while !go.load(Ordering::Acquire) {
                        std::hint::spin_loop();
                    }
                    focus.request_focus();
                })
            };

            go.store(true, Ordering::Release);
            for _ in 0..(iteration % 512) {
                std::hint::spin_loop();
            }
            focus.set_focused(true);
            requester.join().expect("requester thread");

            assert_eq!(
                focus.peek_request(),
                Some(FocusRequest::Focus),
                "a concurrent request_focus must survive set_focused",
            );
        }
    }

    #[test]
    fn concurrent_request_is_never_erased_unapplied_by_the_drain() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // Audit B9 — the host drain seam. take_request() must claim the
        // pending request atomically: with the old peek -> apply ->
        // clear sequence, a request_focus() landing between the peek
        // and the clear was erased UNAPPLIED — the programmatic focus
        // move silently vanished (non-self-healing). Same harness as
        // concurrent_request_focus_survives_set_focused: a busy-wait
        // start flag plus a per-iteration swept delay scans the racer's
        // landing point across the drain window.
        for iteration in 0..40000 {
            let focus = FocusState::new();
            // The drain always has something real to service while the
            // new request races in.
            focus.request_blur();

            let go = Arc::new(AtomicBool::new(false));
            let requester = {
                let focus = focus.clone();
                let go = Arc::clone(&go);
                std::thread::spawn(move || {
                    while !go.load(Ordering::Acquire) {
                        std::hint::spin_loop();
                    }
                    focus.request_focus();
                })
            };

            go.store(true, Ordering::Release);
            for _ in 0..(iteration % 2048) {
                std::hint::spin_loop();
            }
            let taken = focus.take_request();
            requester.join().expect("requester thread");

            let still_pending = focus.peek_request();
            assert!(
                taken == Some(FocusRequest::Focus) || still_pending == Some(FocusRequest::Focus),
                "a request_focus racing the drain must be either taken (applied) or still \
                 pending for the next pass — never erased; iteration {iteration}: \
                 taken {taken:?}, pending {still_pending:?}",
            );
        }
    }

    #[test]
    fn focus_change_and_request_share_one_subscriber_set() {
        // The whole point of unifying to one Observable: a single subscribe
        // covers both flavors of write.
        let registry = Arc::new(DirtyRegistry::new());
        let subscriber = ElementId::new();

        let focus = FocusState::new();
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&registry), DirtyKind::Rebuild);
        let (_snapshot, _lease) = focus.subscribe_dependency_and_snapshot(target);
        assert_eq!(focus.subscriber_count(), 1);

        focus.set_focused(true);
        assert!(registry.is_dirty(subscriber));
        registry.drain();

        focus.request_blur();
        assert!(registry.is_dirty(subscriber));
    }

    #[test]
    fn focus_read_uses_the_same_transactional_observable_edge() {
        use crate::component::DirtyKind;
        use crate::reactive::dependency::{DependencyCapture, DependencySet, SubscriberTarget};

        let registry = Arc::new(DirtyRegistry::new());
        let subscriber = ElementId::new();
        let target =
            SubscriberTarget::new(subscriber, Arc::downgrade(&registry), DirtyKind::Rebuild);
        let focus = FocusState::new();
        let mut committed = DependencySet::default();
        let mut capture = DependencyCapture::new(&mut committed, target);

        assert!(!capture.read(&focus));
        capture.commit();
        assert_eq!(focus.subscriber_count(), 1);

        focus.set_focused(true);
        assert!(registry.is_dirty(subscriber));
    }
}
