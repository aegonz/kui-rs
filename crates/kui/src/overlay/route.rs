//! Unified overlay-route vocabulary.
//!
//! The typed route and request path keeps three concerns independent:
//!
//! 1. **Geometry / placement** — modal vs. popup vs. tooltip
//!    ([`OverlayKind`]).
//! 2. **Barrier behavior** — whether outside presses are absorbed and how
//!    ([`BarrierBehavior`]).
//! 3. **Focus scoping** — whether pushing the overlay saves and later
//!    restores focus ([`FocusScopeBehavior`]).
//!
//! [`OverlayRoute`] is the typed builder consumers use.
//! It carries `BarrierBehavior` and `FocusScopeBehavior` as orthogonal
//! axes, with sensible defaults baked into the `popup` / `modal`
//! constructors so existing call sites keep their current semantics.
//! [`OverlayRoute::into_request`] preserves those typed policies for
//! [`OverlayLayerElement`](crate::overlay::OverlayLayerElement) instead of
//! reconstructing them from [`OverlayKind`].

use std::sync::Arc;

use crate::interaction::ElementId;
use crate::layout::Rect;
use crate::style::Color;

use super::types::{
    OverlayDismissCallback, OverlayKind, OverlayPopAttemptCallback, OverlayRequest,
    OverlayRequestKey, OverlayViewFactory, Placement, PopupWidth,
};
use crate::overlay::callout::CalloutStyle;

/// How an overlay's barrier — the full-area hit-catcher beneath its
/// content but above lower overlays / the user view — handles pointer
/// input.
///
/// Barriers are the runtime mechanism through which outside-press
/// dismissal works today. Decoupling the behavior axis from
/// [`OverlayKind`] lets future call sites mix and match: a non-modal
/// popup that nevertheless installs a full-screen barrier (for
/// hierarchical dismissal in nested overlays), a modal whose backdrop
/// blocks input but does not absorb-and-dismiss, and so on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarrierBehavior {
    /// No barrier element is installed. Outside presses pass through to
    /// whatever element is hit-tested next. Tooltips and ambient hints
    /// use this — they don't intercept input.
    None,

    /// An outside press schedules the route for pop. Default for anchored
    /// popups, dropdowns, and autocomplete.
    DismissOnOutsidePress,

    /// A full-area modal barrier is installed with an optional backdrop
    /// tint. The barrier absorbs all pointer input (cursor, presses,
    /// scroll) so the user view beneath cannot be interacted with.
    /// Whether outside-press dismisses is governed by a separate
    /// `dismiss_on_outside_press` toggle on the route.
    Modal {
        /// Tint color drawn over the user view. `None` means a fully
        /// transparent barrier — input still blocked, but no visual
        /// dimming.
        backdrop: Option<Color>,
    },
}

impl BarrierBehavior {
    /// Whether this barrier behavior blocks pointer interaction with
    /// content beneath the route.
    #[inline]
    pub const fn is_blocking(&self) -> bool {
        matches!(self, Self::Modal { .. })
    }

    /// Whether this barrier behavior dismisses the route on outside
    /// press (independent of whether the press is otherwise absorbed).
    #[inline]
    pub const fn dismisses_on_outside_press(&self) -> bool {
        matches!(self, Self::DismissOnOutsidePress)
    }
}

/// How an overlay route interacts with the keyboard focus stack.
///
/// Distinct from [`BarrierBehavior`] so the *blocking* axis (whether
/// pointer input is absorbed) and the *focus* axis (whether the route
/// owns its own focus scope) move independently. A routed popup may
/// want to push a focus scope (e.g., an in-place editor with its own
/// keyboard shortcuts), and a modal-style barrier may want to keep the
/// caller's focus intact (e.g., a notification overlay).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusScopeBehavior {
    /// The route does not own an isolated focus scope. Focus elsewhere stays
    /// unchanged when the route pops. If focus is inside the disappearing
    /// route, the framework restores its last safe predecessor so focus cannot
    /// dangle in exiting content. Default for anchored popups attached to a
    /// focused field — the field stays focused for the popup's lifetime and
    /// after dismissal.
    #[default]
    Inherit,

    /// The route owns its own focus scope. Pre-push focus is snapshotted
    /// and restored when the route pops. Default for modals — the user's
    /// pre-modal focus target is the natural place to return on
    /// dismiss.
    Isolated,
}

/// The decision an `on_pop_attempt` callback returns to the stack when
/// a route is about to be popped (by Esc, barrier press, or explicit
/// `pop()` call).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopDecision {
    /// Allow the pop to proceed. Default for routes without a custom
    /// `on_pop_attempt` callback.
    Allow,

    /// Veto the pop. The route stays mounted. The caller is responsible
    /// for any UI prompt (e.g., "discard unsaved changes?").
    Veto,
}

impl PopDecision {
    /// Whether the pop is allowed to proceed.
    #[inline]
    pub const fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// A unified, typed builder describing a desired overlay route.
///
/// `OverlayRoute` replaces direct construction of [`OverlayRequest`] at
/// the modifier surface. [`OverlayRoute::into_request`] preserves the
/// builder's geometry, barrier, and focus policies for the
/// [`OverlayLayerElement`](crate::overlay::OverlayLayerElement) runtime.
///
/// Construction starts with a kind-specific factory:
///
/// ```ignore
/// OverlayRoute::popup(anchor_bounds, Placement::BottomStart, factory)
///     .popup_width(PopupWidth::AnchorWidth)
///     .on_pop(move || dismiss_state.set(false))
/// ```
///
/// ```ignore
/// OverlayRoute::modal(factory)
///     .barrier(BarrierBehavior::Modal {
///         backdrop: Some(Color::rgba(0, 0, 0, 102)),
///     })
///     .on_pop(move || close())
/// ```
///
/// The constructors install conventional defaults: a `popup(...)` route gets
/// `BarrierBehavior::DismissOnOutsidePress` and
/// `FocusScopeBehavior::Inherit`; a `modal(...)` route gets
/// `BarrierBehavior::Modal { backdrop: Some(default) }` and
/// `FocusScopeBehavior::Isolated`.
pub struct OverlayRoute {
    request_key: OverlayRequestKey,
    kind: OverlayKind,
    content: OverlayViewFactory,
    barrier: BarrierBehavior,
    focus_scope: FocusScopeBehavior,
    dismiss_on_outside_press: bool,
    dismiss_on_escape: bool,
    on_pop: Option<OverlayDismissCallback>,
    on_pop_attempt: Option<OverlayPopAttemptCallback>,
    focus_region_of: Option<ElementId>,
    callout: Option<CalloutStyle>,
}

impl OverlayRoute {
    /// Construct a route for an anchored popup. Defaults match
    /// [`Popup`](crate::overlay::Popup): outside-press dismissal and inherited
    /// focus.
    #[must_use]
    pub fn popup(anchor: Rect, placement: Placement, content: OverlayViewFactory) -> Self {
        Self {
            request_key: OverlayRequestKey::new(),
            kind: OverlayKind::popup(anchor, placement),
            content,
            barrier: BarrierBehavior::DismissOnOutsidePress,
            focus_scope: FocusScopeBehavior::Inherit,
            dismiss_on_outside_press: true,
            dismiss_on_escape: true,
            on_pop: None,
            on_pop_attempt: None,
            focus_region_of: None,
            callout: None,
        }
    }

    /// Construct a route for a centered modal. Defaults match
    /// [`Modal`](crate::overlay::Modal): a full-area tinted barrier and an
    /// isolated focus scope.
    #[must_use]
    pub fn modal(content: OverlayViewFactory) -> Self {
        Self {
            request_key: OverlayRequestKey::new(),
            kind: OverlayKind::modal(),
            content,
            barrier: BarrierBehavior::Modal {
                backdrop: Some(Color::rgba(0, 0, 0, 102)),
            },
            focus_scope: FocusScopeBehavior::Isolated,
            dismiss_on_outside_press: true,
            dismiss_on_escape: true,
            on_pop: None,
            on_pop_attempt: None,
            focus_region_of: None,
            callout: None,
        }
    }

    /// Override the popup's width measurement contract. Has no effect on
    /// modal routes.
    #[must_use]
    pub fn popup_width(mut self, width: PopupWidth) -> Self {
        if let OverlayKind::Popup {
            anchor,
            placement,
            callout,
            ..
        } = self.kind
        {
            self.kind = OverlayKind::Popup {
                anchor,
                placement,
                width,
                callout,
            };
        }
        self
    }

    /// Attach opt-in callout (beak/notch) styling to the popup. No effect on modals.
    #[must_use]
    pub fn callout(mut self, callout: CalloutStyle) -> Self {
        self.callout = Some(callout);
        self
    }

    /// Override the barrier behavior. Useful when a route needs to
    /// step outside the kind's default — e.g., a popup that opts into
    /// a modal-style backdrop, or a modal that does not absorb input.
    #[must_use]
    pub fn barrier(mut self, barrier: BarrierBehavior) -> Self {
        self.barrier = barrier;
        self
    }

    /// Override the focus scope behavior.
    #[must_use]
    pub fn focus_scope(mut self, focus_scope: FocusScopeBehavior) -> Self {
        self.focus_scope = focus_scope;
        self
    }

    /// Configure whether an installed modal barrier dismisses the route on
    /// outside press. Other barrier behaviors keep their intrinsic policy:
    /// `DismissOnOutsidePress` always dismisses and `None` never does.
    #[must_use]
    pub fn dismiss_on_outside_press(mut self, dismiss: bool) -> Self {
        self.dismiss_on_outside_press = dismiss;
        self
    }

    /// Configure whether `Esc` dismisses the route. Default `true`.
    #[must_use]
    pub fn dismiss_on_escape(mut self, dismiss_on_escape: bool) -> Self {
        self.dismiss_on_escape = dismiss_on_escape;
        self
    }

    /// Register a callback invoked when the route is popped (Esc,
    /// outside press on barrier, or explicit dismissal). Becomes the
    /// request's `on_dismiss` callback.
    #[must_use]
    pub fn on_pop<F>(mut self, on_pop: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_pop = Some(Arc::new(on_pop));
        self
    }

    /// Declare this route as a focus region for the given focused
    /// element. While the route is mounted, presses inside its content
    /// count as "inside" for the focused element's
    /// [`blur_on_outside_press`](crate::state::FocusState::blur_on_outside_press)
    /// observer. Use this for autocomplete dropdowns, expanded
    /// combobox panels, attached menus, etc. — anywhere the user's
    /// click on the overlay logically belongs to the field that owns
    /// it.
    #[must_use]
    pub fn focus_region_of(mut self, element_id: ElementId) -> Self {
        self.focus_region_of = Some(element_id);
        self
    }

    /// Register a callback invoked before this route is popped (by
    /// Esc, an outside-press on the barrier, or an explicit dismiss).
    /// Return [`PopDecision::Veto`] to keep the route mounted —
    /// useful for "unsaved changes" prompts, form validation, etc.
    /// Return [`PopDecision::Allow`] (or no callback) to let the pop
    /// proceed.
    ///
    /// A vetoed pop leaves the overlay in its pre-pop state. Any
    /// follow-up UI (a confirmation dialog, a toast, etc.) is the
    /// caller's responsibility.
    #[must_use]
    pub fn on_pop_attempt<F>(mut self, on_pop_attempt: F) -> Self
    where
        F: Fn() -> PopDecision + Send + Sync + 'static,
    {
        self.on_pop_attempt = Some(Arc::new(on_pop_attempt));
        self
    }

    /// Use a pre-allocated request key. The default is a fresh unique
    /// key per `OverlayRoute`; [`Popup`](crate::overlay::Popup) and
    /// [`Modal`](crate::overlay::Modal) carry stable keys across rebuilds and
    /// apply them through this entry point.
    #[must_use]
    pub fn with_request_key(mut self, key: OverlayRequestKey) -> Self {
        self.request_key = key;
        self
    }

    /// The stable diffing key associated with this route.
    #[inline]
    #[must_use]
    pub fn request_key(&self) -> OverlayRequestKey {
        self.request_key
    }

    /// The route's barrier behavior.
    #[inline]
    #[must_use]
    pub fn barrier_behavior(&self) -> BarrierBehavior {
        self.barrier
    }

    /// The route's focus scope behavior.
    #[inline]
    #[must_use]
    pub fn focus_scope_behavior(&self) -> FocusScopeBehavior {
        self.focus_scope
    }

    /// Convert this route into the declarative request consumed by the
    /// overlay runtime. Geometry, barrier behavior, and focus scope remain
    /// independent typed fields throughout the request path.
    #[must_use]
    pub fn into_request(self) -> OverlayRequest {
        let Self {
            request_key,
            kind,
            content,
            barrier,
            focus_scope,
            dismiss_on_outside_press,
            dismiss_on_escape,
            on_pop,
            on_pop_attempt,
            focus_region_of,
            callout,
        } = self;
        // Thread the builder's callout onto anchored kinds (Popup + Tooltip).
        let kind = match kind {
            OverlayKind::Popup {
                anchor,
                placement,
                width,
                ..
            } => OverlayKind::Popup {
                anchor,
                placement,
                width,
                callout,
            },
            OverlayKind::Tooltip {
                anchor,
                placement,
                delay,
                width,
                follow_cursor,
                ..
            } => OverlayKind::Tooltip {
                anchor,
                placement,
                delay,
                width,
                callout,
                follow_cursor,
            },
            other => other,
        };
        let dismiss_on_outside_press = match barrier {
            BarrierBehavior::DismissOnOutsidePress => true,
            BarrierBehavior::Modal { .. } => dismiss_on_outside_press,
            BarrierBehavior::None => false,
        };
        OverlayRequest {
            key: request_key,
            kind,
            view_factory: content,
            barrier,
            focus_scope,
            dismiss_on_outside_press,
            dismiss_on_escape,
            on_dismiss: on_pop,
            on_pop_attempt,
            focus_region_of,
            // The route does not carry an anchor element; anchored
            // providers (Popup) set `anchor_element` on the request directly.
            anchor_element: None,
            // The provider element that owns the route stamps its tracked
            // generation onto each collected request (audit C-019).
            content_generation: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::AnyView;
    use crate::component::Empty;

    fn empty_factory() -> OverlayViewFactory {
        Arc::new(|| Box::new(Empty) as Box<dyn AnyView>)
    }

    #[test]
    fn popup_route_defaults_match_popup_semantics() {
        let anchor = Rect::from_xywh(10.0, 10.0, 100.0, 30.0);
        let route = OverlayRoute::popup(anchor, Placement::BottomStart, empty_factory());

        assert_eq!(
            route.barrier_behavior(),
            BarrierBehavior::DismissOnOutsidePress,
            "popup routes default to outside-press dismissal"
        );
        assert_eq!(
            route.focus_scope_behavior(),
            FocusScopeBehavior::Inherit,
            "popup routes default to inheriting the parent focus scope; \
             the anchor (typically a focused field) stays focused"
        );
    }

    #[test]
    fn barrier_behavior_has_no_duplicate_pass_through_policy() {
        let source = include_str!("route.rs");
        assert!(
            !source.contains(concat!("Pass", "Through")),
            "BarrierBehavior::None is the sole pass-through policy"
        );
    }

    #[test]
    fn modal_route_defaults_match_modal_semantics() {
        let route = OverlayRoute::modal(empty_factory());

        assert!(matches!(
            route.barrier_behavior(),
            BarrierBehavior::Modal { backdrop: Some(_) }
        ));
        assert_eq!(
            route.focus_scope_behavior(),
            FocusScopeBehavior::Isolated,
            "modal routes default to an isolated focus scope so the \
             pre-modal focus target is restored on pop"
        );
    }

    #[test]
    fn barrier_behavior_blocking_classification() {
        assert!(BarrierBehavior::Modal { backdrop: None }.is_blocking());
        assert!(!BarrierBehavior::None.is_blocking());
        assert!(!BarrierBehavior::DismissOnOutsidePress.is_blocking());
    }

    #[test]
    fn barrier_behavior_outside_press_dismissal_classification() {
        assert!(BarrierBehavior::DismissOnOutsidePress.dismisses_on_outside_press());
        assert!(!BarrierBehavior::None.dismisses_on_outside_press());
        assert!(!BarrierBehavior::Modal { backdrop: None }.dismisses_on_outside_press());
    }

    #[test]
    fn pop_decision_allow_default_classification() {
        assert!(PopDecision::Allow.is_allowed());
        assert!(!PopDecision::Veto.is_allowed());
    }

    #[test]
    fn focus_scope_default_is_inherit() {
        assert_eq!(FocusScopeBehavior::default(), FocusScopeBehavior::Inherit);
    }

    #[test]
    fn popup_route_overrides_apply() {
        let anchor = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        let route = OverlayRoute::popup(anchor, Placement::BottomStart, empty_factory())
            .popup_width(PopupWidth::AnchorWidth)
            .focus_scope(FocusScopeBehavior::Isolated)
            .dismiss_on_escape(false);

        assert_eq!(route.focus_scope_behavior(), FocusScopeBehavior::Isolated);
        let request = route.into_request();
        assert!(!request.dismiss_on_escape);
        match request.kind {
            OverlayKind::Popup { width, .. } => assert_eq!(width, PopupWidth::AnchorWidth),
            _ => panic!("popup route produces Popup geometry"),
        }
    }

    #[test]
    fn into_request_popup_preserves_typed_policies() {
        let anchor = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        let request =
            OverlayRoute::popup(anchor, Placement::BottomStart, empty_factory()).into_request();

        assert_eq!(request.barrier, BarrierBehavior::DismissOnOutsidePress);
        assert_eq!(request.focus_scope, FocusScopeBehavior::Inherit);
        assert!(request.dismiss_on_outside_press);
        assert!(request.dismiss_on_escape);
        assert!(request.on_dismiss.is_none());
        assert!(matches!(request.kind, OverlayKind::Popup { .. }));
    }

    #[test]
    fn into_request_modal_preserves_typed_policies() {
        let request = OverlayRoute::modal(empty_factory()).into_request();

        assert!(matches!(
            request.barrier,
            BarrierBehavior::Modal { backdrop: Some(_) }
        ));
        assert_eq!(request.focus_scope, FocusScopeBehavior::Isolated);
        assert!(request.dismiss_on_outside_press);
        assert!(matches!(request.kind, OverlayKind::Modal));
    }

    #[test]
    fn into_request_none_barrier_disables_outside_press_dismissal() {
        let anchor = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        let request = OverlayRoute::popup(anchor, Placement::BottomStart, empty_factory())
            .barrier(BarrierBehavior::None)
            .into_request();

        assert_eq!(request.barrier, BarrierBehavior::None);
        assert!(!request.dismiss_on_outside_press);
    }

    #[test]
    fn into_request_forwards_on_pop_as_on_dismiss() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let fired = Arc::new(AtomicBool::new(false));
        let fired_clone = fired.clone();
        let request = OverlayRoute::modal(empty_factory())
            .on_pop(move || fired_clone.store(true, Ordering::Relaxed))
            .into_request();

        let callback = request.on_dismiss.expect("on_pop forwards as on_dismiss");
        callback();
        assert!(fired.load(Ordering::Relaxed));
    }

    #[test]
    fn with_request_key_preserves_stable_diffing_key() {
        let supplied = OverlayRequestKey::new();
        let route = OverlayRoute::modal(empty_factory()).with_request_key(supplied);
        assert_eq!(route.request_key(), supplied);
        assert_eq!(route.into_request().key, supplied);
    }

    #[test]
    fn on_pop_attempt_is_preserved_in_request() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let fired = Arc::new(AtomicBool::new(false));
        let fired_clone = fired.clone();
        let request = OverlayRoute::modal(empty_factory())
            .on_pop_attempt(move || {
                fired_clone.store(true, Ordering::Relaxed);
                PopDecision::Veto
            })
            .into_request();
        let callback = request
            .on_pop_attempt
            .expect("on_pop_attempt is present in request");
        let decision = callback();
        assert!(fired.load(Ordering::Relaxed));
        assert!(!decision.is_allowed());
    }

    #[test]
    fn route_without_on_pop_attempt_has_none() {
        let request = OverlayRoute::modal(empty_factory()).into_request();
        assert!(request.on_pop_attempt.is_none());
    }

    #[test]
    fn popup_route_carries_callout_into_request() {
        use crate::overlay::callout::{ArrowSpec, CalloutStyle};
        use crate::style::{Color, Shadow, Stroke};
        let style = CalloutStyle {
            fill: Color::rgba(0x11, 0x11, 0x1b, 0xff),
            border: Stroke::new(Color::WHITE, 1.0),
            corner_radius: 10.0,
            shadow: Shadow::drop(0.0, 6.0, 18.0, Color::rgba(0, 0, 0, 0x73)),
            arrow: ArrowSpec {
                base_width: 16.0,
                height: 8.0,
                edge_inset: 10.0,
            },
        };
        let request = OverlayRoute::popup(
            Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
            Placement::Top,
            empty_factory(),
        )
        .callout(style)
        .into_request();
        match request.kind {
            OverlayKind::Popup { callout, .. } => assert_eq!(callout, Some(style)),
            _ => panic!(),
        }
    }
}
