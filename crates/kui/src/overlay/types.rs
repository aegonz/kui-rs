//! Overlay type definitions.
//!
//! This module defines the core types for the overlay system:
//! - [`OverlayKind`] - The type of overlay (modal, popup, or tooltip)
//! - [`OverlayRequest`] - Declarative request describing an overlay to show
//! - [`Placement`] - Positioning strategy for popups and tooltips

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::component::AnyView;
use crate::layout::{Point, Rect};
use crate::overlay::callout::CalloutStyle;
use crate::overlay::route::{BarrierBehavior, FocusScopeBehavior};

/// Counter for generating stable declarative overlay request keys.
static NEXT_OVERLAY_REQUEST_KEY: AtomicU64 = AtomicU64::new(1);

/// Placement strategy for anchored overlays (popups, tooltips).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Placement {
    /// Above the anchor element.
    Top,
    /// Above and aligned to the left edge.
    TopStart,
    /// Above and aligned to the right edge.
    TopEnd,
    /// Below the anchor element.
    #[default]
    Bottom,
    /// Below and aligned to the left edge.
    BottomStart,
    /// Below and aligned to the right edge.
    BottomEnd,
    /// To the left of the anchor element.
    Left,
    /// To the left and aligned to the top edge.
    LeftStart,
    /// To the left and aligned to the bottom edge.
    LeftEnd,
    /// To the right of the anchor element.
    Right,
    /// To the right and aligned to the top edge.
    RightStart,
    /// To the right and aligned to the bottom edge.
    RightEnd,
    /// At a specific point (e.g., mouse position).
    Point(Point),
}

impl Placement {
    /// Calculate the position for an overlay of given size relative to an anchor rect.
    ///
    /// Returns the top-left corner of where the overlay should be placed.
    pub fn position(&self, anchor: Rect, overlay_size: crate::layout::Size, gap: f32) -> Point {
        let anchor_left = anchor.left();
        let anchor_top = anchor.top();
        let anchor_width = anchor.width();
        let anchor_height = anchor.height();

        match self {
            Self::Top => Point::new(
                anchor_left + (anchor_width - overlay_size.width) / 2.0,
                anchor_top - overlay_size.height - gap,
            ),
            Self::TopStart => Point::new(anchor_left, anchor_top - overlay_size.height - gap),
            Self::TopEnd => Point::new(
                anchor_left + anchor_width - overlay_size.width,
                anchor_top - overlay_size.height - gap,
            ),
            Self::Bottom => Point::new(
                anchor_left + (anchor_width - overlay_size.width) / 2.0,
                anchor_top + anchor_height + gap,
            ),
            Self::BottomStart => Point::new(anchor_left, anchor_top + anchor_height + gap),
            Self::BottomEnd => Point::new(
                anchor_left + anchor_width - overlay_size.width,
                anchor_top + anchor_height + gap,
            ),
            Self::Left => Point::new(
                anchor_left - overlay_size.width - gap,
                anchor_top + (anchor_height - overlay_size.height) / 2.0,
            ),
            Self::LeftStart => Point::new(anchor_left - overlay_size.width - gap, anchor_top),
            Self::LeftEnd => Point::new(
                anchor_left - overlay_size.width - gap,
                anchor_top + anchor_height - overlay_size.height,
            ),
            Self::Right => Point::new(
                anchor_left + anchor_width + gap,
                anchor_top + (anchor_height - overlay_size.height) / 2.0,
            ),
            Self::RightStart => Point::new(anchor_left + anchor_width + gap, anchor_top),
            Self::RightEnd => Point::new(
                anchor_left + anchor_width + gap,
                anchor_top + anchor_height - overlay_size.height,
            ),
            Self::Point(point) => *point,
        }
    }

    /// Get the opposite placement (for flipping when constrained).
    #[must_use]
    pub const fn opposite(&self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::TopStart => Self::BottomStart,
            Self::TopEnd => Self::BottomEnd,
            Self::Bottom => Self::Top,
            Self::BottomStart => Self::TopStart,
            Self::BottomEnd => Self::TopEnd,
            Self::Left => Self::Right,
            Self::LeftStart => Self::RightStart,
            Self::LeftEnd => Self::RightEnd,
            Self::Right => Self::Left,
            Self::RightStart => Self::LeftStart,
            Self::RightEnd => Self::LeftEnd,
            Self::Point(p) => Self::Point(*p),
        }
    }
}

/// How a popup/tooltip is bounded horizontally during measurement.
///
/// Drives the `at_most(...)` value the overlay layer proposes to the
/// popup's content. Lets `.fill_width()` inside a popup resolve to a
/// popup-relevant size (anchor width, a fixed cap) instead of the entire
/// window — which is what `Window` (the default) would mean.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PopupWidth {
    /// Bounded by the window's width. This is the default measurement
    /// contract, allowing popup content to grow up to the viewport width.
    #[default]
    Window,
    /// Bounded by the anchor's width. Use this for dropdowns and similar
    /// controls that should match their trigger; pair with `.fill_width()`
    /// inside the popup content to actually stretch to that width.
    AnchorWidth,
    /// Bounded by an explicit value in points. Equivalent to wrapping the
    /// popup content in `.max_width(v)`, but additionally makes
    /// `.fill_width()` inside the popup resolve to `v` (because the
    /// proposal — not just the cap — is `at_most(v)`).
    Fixed(f32),
}

/// Two-axis outcome of an overlay mutation (audit C-019).
///
/// The container maps each axis to a different retained-overlay cost:
/// [`Self::structural`] refreshes the live id/path census and schedules the
/// overlay layer's scoped layout island, while a purely [`Self::positional`]
/// change only schedules a plain layout pass — `layout_overlays` runs on every
/// pass and repositions the entry against its updated kind. Neither axis by
/// itself requires a user-root relayout; an independent main-tree structural
/// change or resize still takes the full-layout fallback. Both axes can be set
/// on one update (content changed AND the anchor moved); the structural axis
/// then dominates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[must_use]
pub struct OverlayChange {
    /// Overlay content, structure, or interaction contract changed:
    /// the content reconcile reported a change, the content type
    /// swapped, the kind changed variant (popup ↔ tooltip ↔ modal), or
    /// an independent barrier, focus-scope, or dismiss policy flipped.
    pub structural: bool,
    /// Placement fields of an anchored kind moved (e.g. a follow-cursor
    /// tooltip's `Placement::Point` tracking the pointer) without any
    /// structural or interaction-policy change accompanying them.
    pub positional: bool,
}

impl OverlayChange {
    /// No change on either axis.
    pub const NONE: Self = Self {
        structural: false,
        positional: false,
    };
    /// A structural change (overlay shown, dismissed, content changed).
    pub const STRUCTURAL: Self = Self {
        structural: true,
        positional: false,
    };

    /// Whether any axis changed.
    #[inline]
    #[must_use]
    pub const fn any(self) -> bool {
        self.structural || self.positional
    }
}

impl std::ops::BitOrAssign for OverlayChange {
    fn bitor_assign(&mut self, rhs: Self) {
        self.structural |= rhs.structural;
        self.positional |= rhs.positional;
    }
}

/// The kind of overlay being displayed.
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayKind {
    /// A centered dialog presentation.
    ///
    /// Interaction blocking is controlled independently by
    /// [`OverlayShowOptions::barrier`]; choosing modal geometry does not grant
    /// pointer or focus authority by itself.
    Modal,

    /// A popup anchored to an element.
    Popup {
        /// The anchor element's bounds.
        anchor: Rect,
        /// The preferred placement relative to the anchor.
        placement: Placement,
        /// How the popup is bounded horizontally during measurement.
        width: PopupWidth,
        /// Opt-in callout (beak/notch) styling drawn by the overlay layer.
        /// `None` ⇒ plain anchored overlay (today's behavior).
        callout: Option<CalloutStyle>,
    },

    /// A tooltip that appears after a delay.
    Tooltip {
        /// The anchor element's bounds.
        anchor: Rect,
        /// The preferred placement relative to the anchor.
        placement: Placement,
        /// Delay before showing the tooltip.
        delay: Duration,
        /// How the tooltip is bounded horizontally during measurement.
        width: PopupWidth,
        /// Opt-in callout (beak/notch) styling drawn by the overlay layer.
        /// `None` ⇒ plain anchored overlay (today's behavior).
        callout: Option<CalloutStyle>,
        /// When `true`, this tooltip tracks the pointer (its `placement` is a
        /// live `Placement::Point`); the overlay layer snaps its origin each
        /// frame instead of easing, and the provider re-emits it on every move.
        follow_cursor: bool,
    },
}

impl OverlayKind {
    /// Create a modal overlay.
    #[inline]
    pub const fn modal() -> Self {
        Self::Modal
    }

    /// Create a popup overlay with the default `PopupWidth::Window`.
    #[inline]
    pub const fn popup(anchor: Rect, placement: Placement) -> Self {
        Self::popup_with_width(anchor, placement, PopupWidth::Window)
    }

    /// Create a popup overlay with an explicit width contract.
    #[inline]
    pub const fn popup_with_width(anchor: Rect, placement: Placement, width: PopupWidth) -> Self {
        Self::Popup {
            anchor,
            placement,
            width,
            callout: None,
        }
    }

    /// Create a tooltip overlay with the default `PopupWidth::Window`.
    #[inline]
    pub const fn tooltip(anchor: Rect, placement: Placement, delay: Duration) -> Self {
        Self::tooltip_with_width(anchor, placement, delay, PopupWidth::Window)
    }

    /// Create a tooltip overlay with an explicit width contract.
    #[inline]
    pub const fn tooltip_with_width(
        anchor: Rect,
        placement: Placement,
        delay: Duration,
        width: PopupWidth,
    ) -> Self {
        Self::Tooltip {
            anchor,
            placement,
            delay,
            width,
            callout: None,
            follow_cursor: false,
        }
    }

    /// The anchor rect of a popup or tooltip. A modal has none.
    #[inline]
    pub(crate) const fn anchor(&self) -> Option<Rect> {
        match self {
            Self::Popup { anchor, .. } | Self::Tooltip { anchor, .. } => Some(*anchor),
            Self::Modal => None,
        }
    }

    /// Mutable access to the anchor rect of a popup or tooltip. A modal has
    /// none.
    #[inline]
    pub(crate) const fn anchor_mut(&mut self) -> Option<&mut Rect> {
        match self {
            Self::Popup { anchor, .. } | Self::Tooltip { anchor, .. } => Some(anchor),
            Self::Modal => None,
        }
    }
}

/// Unique identifier for an overlay instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OverlayId(pub(crate) u64);

impl OverlayId {
    /// Create a new overlay ID.
    #[inline]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Get the raw ID value.
    #[inline]
    pub const fn value(&self) -> u64 {
        self.0
    }
}

/// Stable key for a declarative overlay request.
///
/// Request keys let the container update/diff overlays across rebuilds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OverlayRequestKey(pub(crate) u64);

impl OverlayRequestKey {
    /// Create a new unique overlay request key.
    #[inline]
    pub fn new() -> Self {
        Self(NEXT_OVERLAY_REQUEST_KEY.fetch_add(1, Ordering::Relaxed))
    }

    /// Get the raw key value.
    #[inline]
    pub const fn value(&self) -> u64 {
        self.0
    }
}

impl Default for OverlayRequestKey {
    fn default() -> Self {
        Self::new()
    }
}

/// Factory used to build overlay view content on demand.
pub type OverlayViewFactory = Arc<dyn Fn() -> Box<dyn AnyView> + Send + Sync>;

/// Optional callback invoked when an overlay is dismissed.
pub type OverlayDismissCallback = Arc<dyn Fn() + Send + Sync>;

/// Optional callback invoked before an overlay is popped from the stack.
///
/// Returns [`PopDecision`](crate::overlay::PopDecision) to allow or veto
/// the pop. Used by routes that need to prompt for unsaved changes,
/// validate state, etc., before letting an Esc/outside-press dismissal
/// proceed. Veto leaves the overlay mounted; the caller is responsible
/// for any follow-up UI.
pub type OverlayPopAttemptCallback = Arc<dyn Fn() -> crate::overlay::PopDecision + Send + Sync>;

/// Options controlling runtime behavior when showing/updating an overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayShowOptions {
    /// Pointer barrier policy, independent of overlay geometry.
    pub barrier: BarrierBehavior,
    /// Focus save/restore policy, independent of overlay geometry.
    pub focus_scope: FocusScopeBehavior,
    /// Whether an installed modal barrier should dismiss on outside press.
    /// `DismissOnOutsidePress` always dismisses; `None` never does.
    pub dismiss_on_outside_press: bool,
    /// Whether `Esc` should dismiss this overlay. Mirrors HTML
    /// `<dialog closedby="any">` semantics; modals that own keyboard
    /// shortcuts opt out via `Modal::dismiss_on_escape(false)`.
    pub dismiss_on_escape: bool,
    /// Element id this overlay should count as a focus region for. See
    /// [`OverlayRequest::focus_region_of`] for the contract.
    pub focus_region_of: Option<crate::interaction::ElementId>,
}

impl OverlayShowOptions {
    /// Create options with explicit barrier and focus-scope policies.
    /// Modal barriers dismiss on outside press by default; callers such
    /// as `Modal::dismiss_on_backdrop(false)` can opt out with
    /// [`Self::with_dismiss_on_outside_press`].
    #[inline]
    pub const fn new(barrier: BarrierBehavior, focus_scope: FocusScopeBehavior) -> Self {
        Self {
            barrier,
            focus_scope,
            dismiss_on_outside_press: matches!(
                barrier,
                BarrierBehavior::DismissOnOutsidePress | BarrierBehavior::Modal { .. }
            ),
            dismiss_on_escape: true,
            focus_region_of: None,
        }
    }

    /// Override outside-press dismissal for a modal barrier.
    #[inline]
    #[must_use]
    pub const fn with_dismiss_on_outside_press(mut self, dismiss: bool) -> Self {
        self.dismiss_on_outside_press = match self.barrier {
            BarrierBehavior::DismissOnOutsidePress => true,
            BarrierBehavior::Modal { .. } => dismiss,
            BarrierBehavior::None => false,
        };
        self
    }

    /// Override the Esc-dismiss policy.
    #[inline]
    #[must_use]
    pub const fn with_dismiss_on_escape(mut self, dismiss_on_escape: bool) -> Self {
        self.dismiss_on_escape = dismiss_on_escape;
        self
    }

    /// Attach the overlay to a focused element's owned region.
    #[inline]
    #[must_use]
    pub const fn with_focus_region_of(mut self, element_id: crate::interaction::ElementId) -> Self {
        self.focus_region_of = Some(element_id);
        self
    }
}

impl Default for OverlayShowOptions {
    fn default() -> Self {
        Self::new(
            BarrierBehavior::DismissOnOutsidePress,
            FocusScopeBehavior::Inherit,
        )
    }
}

/// Declarative request describing a desired overlay.
pub struct OverlayRequest {
    /// Stable key used for diffing against active overlays.
    pub key: OverlayRequestKey,
    /// Requested overlay kind and geometry behavior.
    pub kind: OverlayKind,
    /// Builds a fresh overlay view for reconciliation.
    pub view_factory: OverlayViewFactory,
    /// Pointer barrier policy, independent of [`Self::kind`].
    pub barrier: BarrierBehavior,
    /// Focus save/restore policy, independent of [`Self::kind`].
    pub focus_scope: FocusScopeBehavior,
    /// Whether an installed modal barrier dismisses on outside press.
    pub dismiss_on_outside_press: bool,
    /// Whether `Esc` should dismiss this overlay.
    pub dismiss_on_escape: bool,
    /// Optional callback invoked when the overlay is dismissed.
    pub on_dismiss: Option<OverlayDismissCallback>,
    /// Optional callback invoked before an overlay is popped. See
    /// [`OverlayPopAttemptCallback`].
    pub on_pop_attempt: Option<OverlayPopAttemptCallback>,
    /// Element id this overlay is a focus region for. When set, presses
    /// inside this overlay's content count as "inside" for the
    /// referenced focused element's [`blur_on_outside_press`] check —
    /// the overlay is treated as an extension of the focused element's
    /// owned region. Used by call sites like an autocomplete dropdown
    /// attached to a focused text field, where clicks on results should
    /// not blur the field.
    ///
    /// [`blur_on_outside_press`]: crate::state::FocusState::blur_on_outside_press
    pub focus_region_of: Option<crate::interaction::ElementId>,
    /// Element whose ABSOLUTE window-space bounds should override the
    /// locally-captured anchor rect on this request's [`OverlayKind`].
    ///
    /// Single-pass `layout` only ever sees an element's LOCAL rect (origin
    /// `ZERO` + measured size) — the parent assigns the window origin
    /// afterwards via `cached_child_bounds`. So an anchored overlay
    /// provider (popup, tooltip) can only capture a local anchor at layout
    /// time, which would place every overlay at `(0, 0)`. When this field
    /// is `Some`, `refresh_declarative_anchor_overlays` resolves the
    /// element's absolute bounds via
    /// [`ViewContainer::element_bounds`](crate::view_host::ViewContainer::element_bounds)
    /// — which runs after the main tree layout — and rewrites the anchor
    /// origin to the absolute one, keeping the locally-measured size.
    ///
    /// `None` means "use the anchor rect on the kind verbatim" — e.g. a
    /// context menu opened at an explicit pointer `Point`, where there is
    /// no trigger element to anchor to.
    pub anchor_element: Option<crate::interaction::ElementId>,
    /// Provider content generation (audit C-019). The emitting element
    /// bumps its counter whenever its rebuild replaced the content view
    /// factory (conservatively: on every provider rebuild) and stamps it
    /// here, so two requests with the same [`Self::key`] and equal
    /// generations are guaranteed to build content with identical props.
    /// The declarative sync uses this to skip the content build + the
    /// force-marked reconcile on frames where only the kind moved (a
    /// follow-cursor tooltip tracking the pointer) — the fresh-props
    /// contract of `update_overlay` applies only across a generation
    /// change. Mark-free closure drift inside `build_view` is the same
    /// accepted deferral as the pure-paint sync skip (audit G8).
    pub content_generation: u64,
}

impl OverlayRequest {
    /// Build a fresh view from the request's content factory.
    #[inline]
    pub fn build_view(&self) -> Box<dyn AnyView> {
        (self.view_factory)()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Size;

    #[test]
    fn test_placement_default() {
        assert_eq!(Placement::default(), Placement::Bottom);
    }

    #[test]
    fn test_placement_position_top() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(80.0, 20.0);
        let pos = Placement::Top.position(anchor, size, 5.0);

        // Centered above anchor
        assert_eq!(pos.x, 100.0 + (50.0 - 80.0) / 2.0);
        assert_eq!(pos.y, 100.0 - 20.0 - 5.0);
    }

    #[test]
    fn test_placement_position_bottom() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(80.0, 20.0);
        let pos = Placement::Bottom.position(anchor, size, 5.0);

        // Centered below anchor
        assert_eq!(pos.x, 100.0 + (50.0 - 80.0) / 2.0);
        assert_eq!(pos.y, 100.0 + 30.0 + 5.0);
    }

    #[test]
    fn test_placement_position_left() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let pos = Placement::Left.position(anchor, size, 5.0);

        // Centered to the left of anchor
        assert_eq!(pos.x, 100.0 - 40.0 - 5.0);
        assert_eq!(pos.y, 100.0 + (30.0 - 20.0) / 2.0);
    }

    #[test]
    fn test_placement_position_right() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let pos = Placement::Right.position(anchor, size, 5.0);

        // Centered to the right of anchor
        assert_eq!(pos.x, 100.0 + 50.0 + 5.0);
        assert_eq!(pos.y, 100.0 + (30.0 - 20.0) / 2.0);
    }

    #[test]
    fn test_placement_position_top_start() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let pos = Placement::TopStart.position(anchor, size, 5.0);

        assert_eq!(pos.x, 100.0);
        assert_eq!(pos.y, 100.0 - 20.0 - 5.0);
    }

    #[test]
    fn test_placement_position_top_end() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let pos = Placement::TopEnd.position(anchor, size, 5.0);

        assert_eq!(pos.x, 100.0 + 50.0 - 40.0);
        assert_eq!(pos.y, 100.0 - 20.0 - 5.0);
    }

    #[test]
    fn test_placement_position_bottom_start() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let pos = Placement::BottomStart.position(anchor, size, 5.0);

        assert_eq!(pos.x, 100.0);
        assert_eq!(pos.y, 100.0 + 30.0 + 5.0);
    }

    #[test]
    fn test_placement_position_bottom_end() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let pos = Placement::BottomEnd.position(anchor, size, 5.0);

        assert_eq!(pos.x, 100.0 + 50.0 - 40.0);
        assert_eq!(pos.y, 100.0 + 30.0 + 5.0);
    }

    #[test]
    fn test_placement_position_left_start() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let pos = Placement::LeftStart.position(anchor, size, 5.0);

        assert_eq!(pos.x, 100.0 - 40.0 - 5.0);
        assert_eq!(pos.y, 100.0);
    }

    #[test]
    fn test_placement_position_left_end() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let pos = Placement::LeftEnd.position(anchor, size, 5.0);

        assert_eq!(pos.x, 100.0 - 40.0 - 5.0);
        assert_eq!(pos.y, 100.0 + 30.0 - 20.0);
    }

    #[test]
    fn test_placement_position_right_start() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let pos = Placement::RightStart.position(anchor, size, 5.0);

        assert_eq!(pos.x, 100.0 + 50.0 + 5.0);
        assert_eq!(pos.y, 100.0);
    }

    #[test]
    fn test_placement_position_right_end() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let pos = Placement::RightEnd.position(anchor, size, 5.0);

        assert_eq!(pos.x, 100.0 + 50.0 + 5.0);
        assert_eq!(pos.y, 100.0 + 30.0 - 20.0);
    }

    #[test]
    fn test_placement_position_point() {
        let anchor = Rect::from_xywh(100.0, 100.0, 50.0, 30.0);
        let size = Size::new(40.0, 20.0);
        let point = Point::new(200.0, 300.0);
        let pos = Placement::Point(point).position(anchor, size, 5.0);

        assert_eq!(pos, point);
    }

    #[test]
    fn test_placement_opposite() {
        assert!(matches!(Placement::Top.opposite(), Placement::Bottom));
        assert!(matches!(Placement::Bottom.opposite(), Placement::Top));
        assert!(matches!(Placement::Left.opposite(), Placement::Right));
        assert!(matches!(Placement::Right.opposite(), Placement::Left));
        assert!(matches!(
            Placement::TopStart.opposite(),
            Placement::BottomStart
        ));
        assert!(matches!(Placement::TopEnd.opposite(), Placement::BottomEnd));
        assert!(matches!(
            Placement::BottomStart.opposite(),
            Placement::TopStart
        ));
        assert!(matches!(Placement::BottomEnd.opposite(), Placement::TopEnd));
        assert!(matches!(
            Placement::LeftStart.opposite(),
            Placement::RightStart
        ));
        assert!(matches!(Placement::LeftEnd.opposite(), Placement::RightEnd));
        assert!(matches!(
            Placement::RightStart.opposite(),
            Placement::LeftStart
        ));
        assert!(matches!(Placement::RightEnd.opposite(), Placement::LeftEnd));
    }

    #[test]
    fn test_placement_point_opposite() {
        let point = Point::new(10.0, 20.0);
        let opposite = Placement::Point(point).opposite();
        assert!(matches!(opposite, Placement::Point(p) if p == point));
    }

    #[test]
    fn overlay_kind_modal_is_fieldless_geometry() {
        let source = include_str!("types.rs");
        assert!(
            !source.contains(concat!("backdrop", ": bool")),
            "OverlayKind geometry must not carry barrier presentation state"
        );
        assert!(
            !source.contains(concat!("pub const fn modal(backdrop", ": bool)")),
            "the modal constructor must not accept barrier presentation state"
        );
    }

    #[test]
    fn test_overlay_kind_modal() {
        let kind = OverlayKind::modal();
        assert!(matches!(kind, OverlayKind::Modal));
    }

    #[test]
    fn test_overlay_kind_popup() {
        let anchor = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        let kind = OverlayKind::popup(anchor, Placement::Bottom);
        assert!(matches!(kind, OverlayKind::Popup { .. }));
    }

    #[test]
    fn test_overlay_kind_tooltip() {
        let anchor = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        let delay = Duration::from_millis(500);
        let kind = OverlayKind::tooltip(anchor, Placement::Top, delay);
        assert!(matches!(kind, OverlayKind::Tooltip { .. }));
    }

    #[test]
    fn tooltip_ctor_defaults_follow_cursor_off() {
        let anchor = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let kind = OverlayKind::tooltip(anchor, Placement::Top, Duration::from_millis(0));
        assert!(
            matches!(
                kind,
                OverlayKind::Tooltip {
                    follow_cursor: false,
                    ..
                }
            ),
            "plain tooltip ctor must default follow_cursor to false"
        );
    }

    #[test]
    fn test_overlay_id() {
        let id = OverlayId::new(42);
        assert_eq!(id.value(), 42);

        let id2 = OverlayId::new(42);
        assert_eq!(id, id2);

        let id3 = OverlayId::new(43);
        assert_ne!(id, id3);
    }

    #[test]
    fn test_overlay_id_hash() {
        use std::collections::HashSet;

        let mut set = HashSet::new();
        set.insert(OverlayId::new(1));
        set.insert(OverlayId::new(2));
        set.insert(OverlayId::new(1)); // duplicate

        assert_eq!(set.len(), 2);
    }

    #[test]
    fn test_overlay_request_key_new_unique() {
        let a = OverlayRequestKey::new();
        let b = OverlayRequestKey::new();
        assert_ne!(a, b);
    }

    #[test]
    fn test_overlay_request_build_view() {
        use crate::component::Empty;

        let request = OverlayRequest {
            key: OverlayRequestKey::new(),
            kind: OverlayKind::modal(),
            view_factory: Arc::new(|| Box::new(Empty)),
            barrier: BarrierBehavior::Modal { backdrop: None },
            focus_scope: FocusScopeBehavior::Isolated,
            dismiss_on_outside_press: true,
            dismiss_on_escape: true,
            on_dismiss: None,
            on_pop_attempt: None,
            focus_region_of: None,
            anchor_element: None,
            content_generation: 0,
        };

        let view = request.build_view();
        assert_eq!(
            view.expected_element_type_id(),
            std::any::TypeId::of::<crate::component::EmptyElement>()
        );
    }

    #[test]
    fn test_overlay_show_options_default() {
        let options = OverlayShowOptions::default();
        assert_eq!(options.barrier, BarrierBehavior::DismissOnOutsidePress);
        assert_eq!(options.focus_scope, FocusScopeBehavior::Inherit);
        assert!(options.dismiss_on_outside_press);
        assert!(
            !OverlayShowOptions::new(BarrierBehavior::None, FocusScopeBehavior::Inherit)
                .dismiss_on_outside_press
        );
    }

    #[test]
    fn popup_kind_carries_callout() {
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
        let kind = OverlayKind::Popup {
            anchor: Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
            placement: Placement::Top,
            width: PopupWidth::Window,
            callout: Some(style),
        };
        match kind {
            OverlayKind::Popup { callout, .. } => assert_eq!(callout, Some(style)),
            _ => panic!(),
        }
    }
}
