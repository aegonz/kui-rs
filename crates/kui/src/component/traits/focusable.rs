//! `Focusable` capability trait — split off from [`Element`].
//!
//! Focus participation is opt-in. Most elements never override these methods,
//! so they are not part of the [`Element`](super::Element) trait surface.
//! Elements that participate in focus implement `Focusable` directly and
//! return `Some(self)` from [`Element::as_focusable`](super::Element::as_focusable)
//! / [`Element::as_focusable_mut`](super::Element::as_focusable_mut).
//!
//! The framework keeps calling `element.focus_behavior()` and friends on
//! `dyn AnyElement` — those methods delegate through `as_focusable*` so the
//! call surface is unchanged for consumers.

use crate::interaction::{FocusBehavior, FocusRestorePolicy};
use crate::layout::{Rect, Size};

/// Focus participation surface for an element.
///
/// Implement this trait on elements that need to receive keyboard focus,
/// participate in focus traversal, or carry pending focus requests.
/// Elements that do not implement `Focusable` behave as if the framework
/// called the default methods below — they have `FocusBehavior::none()`,
/// no pending requests, and clear their tentative focus on disable.
pub trait Focusable: Send + 'static {
    /// Returns this element's focus behavior.
    ///
    /// Override for interactive elements like text inputs and buttons
    /// that need to receive keyboard events or participate in traversal.
    #[inline]
    fn focus_behavior(&self) -> FocusBehavior {
        FocusBehavior::none()
    }

    /// Returns whether focus cleared by a temporary non-focusable state should
    /// be restored when the same element becomes focusable again.
    #[inline]
    fn focus_restore_policy(&self) -> FocusRestorePolicy {
        FocusRestorePolicy::Clear
    }

    /// Returns true when this element's subtree should receive one-shot
    /// automatic focus after the current layout pass.
    ///
    /// **Census contract (audit G8).** The host's post-layout auto-focus
    /// scan only runs when the process-wide arm generation moved since
    /// its last claim. The [`AutoFocus`](crate::component::interactive::AutoFocus)
    /// wrapper bumps it at every arm site; a custom implementation that
    /// arms its pending flag from element fields MUST call
    /// [`kui::state::notify_auto_focus_armed`](crate::state::notify_auto_focus_armed)
    /// after arming, or the scan provably-skips the frame and the
    /// auto-focus never applies (debug builds panic at the gate when
    /// they catch a silent arm).
    #[inline]
    fn auto_focus_pending(&self) -> bool {
        false
    }

    /// Clear a pending automatic focus request after the framework has tried
    /// to focus the first focusable descendant.
    #[inline]
    fn clear_auto_focus_pending(&mut self) {}

    /// Returns a pending programmatic focus request the host should apply
    /// during its post-layout pass, or `None` if the element has no pending
    /// request.
    ///
    /// Distinct from [`auto_focus_pending`](Self::auto_focus_pending) so the
    /// host can distinguish "one-shot mount-time autofocus" from "user-driven
    /// programmatic focus requests" — both end up moving focus, but the
    /// latter can also request release.
    ///
    /// **Census contract (audit G8).** The host's post-layout request
    /// scan is NOT a per-frame walk: it only runs when the process-wide
    /// focus-request generation moved since the host's last claim.
    /// [`FocusState::request_focus`](crate::state::FocusState::request_focus) /
    /// [`request_blur`](crate::state::FocusState::request_blur) bump the
    /// generation internally — elements backing their request with a
    /// `FocusState` are covered automatically. An implementation that
    /// arms its request from plain element fields (set in `update()` /
    /// rebuild or an event handler) MUST call
    /// [`kui::state::notify_focus_request_armed`](crate::state::notify_focus_request_armed)
    /// after arming, or the scan provably-skips the frame and the
    /// request is never applied (debug builds panic at the gate when
    /// they catch a silent arm).
    #[inline]
    fn pending_focus_request(&self) -> Option<crate::state::FocusRequest> {
        None
    }

    /// Clear a pending programmatic focus request.
    ///
    /// Composition seam for the default
    /// [`take_pending_focus_request`](Self::take_pending_focus_request):
    /// the host no longer calls this directly (it drains via the atomic
    /// take), but implementors that store their request in plain fields
    /// implement the peek/clear pair and inherit a correct take.
    #[inline]
    fn clear_pending_focus_request(&mut self) {}

    /// Atomically drain the pending programmatic focus request: return
    /// it and clear it in one step (audit B9).
    ///
    /// The host applies focus through THIS method so the value applied
    /// is exactly the value drained — with peek and clear as separate
    /// host calls, a `request_focus()` landing between them was erased
    /// unapplied. The drain happens whether or not the host's apply
    /// succeeds, so a failed apply doesn't loop on the next pass.
    ///
    /// The default composes [`pending_focus_request`] +
    /// [`clear_pending_focus_request`], which is atomic for elements
    /// whose request lives in plain fields (`&mut self` excludes
    /// concurrent writers). Elements backed by SHARED interior-mutable
    /// state reachable from other threads (e.g. a [`FocusState`] handle
    /// cloned into async tasks) must override this with a truly atomic
    /// take — see `TextFieldElement`.
    ///
    /// [`pending_focus_request`]: Self::pending_focus_request
    /// [`clear_pending_focus_request`]: Self::clear_pending_focus_request
    /// [`FocusState`]: crate::state::FocusState
    #[inline]
    fn take_pending_focus_request(&mut self) -> Option<crate::state::FocusRequest> {
        let request = self.pending_focus_request();
        self.clear_pending_focus_request();
        request
    }

    /// Returns true if this element has opted into framework-driven blur
    /// on outside press. When true and the element is the currently
    /// focused target, the press dispatch clears focus on any press that
    /// lands outside the element's bounds. Default `false`: focus is
    /// preserved on press over non-focusable hits, matching DOM, AppKit,
    /// SwiftUI, etc. Elements typically delegate this to their bound
    /// `FocusState`'s `outside_press_blur_enabled()` flag.
    #[inline]
    fn wants_outside_press_blur(&self) -> bool {
        false
    }

    /// Returns true when this element consumes committed text while
    /// focused (text fields and future editable surfaces).
    ///
    /// The window task polls
    /// `ViewContainer::focused_element_accepts_text_input` after event
    /// processing and mirrors the answer into
    /// `winit::Window::set_ime_allowed`, so the OS input method (CJK
    /// composition, dead keys) is active exactly while such an element
    /// is focused. Leave `false` (the default) for elements that handle
    /// keys but not text — enabling IME globally would swallow plain
    /// keystrokes into composition on some layouts (audit C-004).
    #[inline]
    fn accepts_text_input(&self) -> bool {
        false
    }

    /// The caret's rectangle in this element's own coordinates, for the
    /// element laid out at `size`. While a text input is focused, the
    /// window hands it, in window coordinates, to the OS input method,
    /// which opens its candidate window there. Answer only where
    /// [`Self::accepts_text_input`] is `true`; the default, `None`, sends
    /// no area. Called after layout on every produced frame while the
    /// element is focused, so it must not allocate.
    ///
    /// Edge cases, as `TextField` answers and the window reports:
    ///
    /// - With a selection, the area is the caret end (the end that moves
    ///   with the keys), not the selection.
    /// - During composition, it follows the composition's own cursor
    ///   inside the preedit text (`TextField::render_caret_index`), which
    ///   is where the caret is drawn.
    /// - A field scrolled out of its clipping viewport still reports its
    ///   area, outside the viewport: the window adds the cached child
    ///   bounds along the focus path (scroll offsets included) and clips
    ///   nothing.
    /// - A render-only transform above the field (`.offset`, `.scale` and
    ///   the like on `TransformEffect`) is not applied: the area is where
    ///   layout placed the field.
    /// - The window finds the focused element once for the IME switch and
    ///   the area (`ViewContainer::focused_text_input`). When the cached
    ///   focus path no longer leads to the focused element (a tree change
    ///   before layout re-validates it), the tree is searched, so the IME
    ///   switch still follows the element; the area is then not reported,
    ///   since the cached positions along the path are stale, and the next
    ///   layout reports it again.
    #[inline]
    fn ime_cursor_area(&self, _size: Size) -> Option<Rect> {
        None
    }
}
