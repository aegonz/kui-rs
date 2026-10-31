//! First-class scrollbar element.
//!
//! `ScrollViewElement` composes one or two of these as children, alongside
//! its content child. Each scrollbar:
//!
//! * Has its own [`ElementId`], so hit-test and cursor resolution find it
//!   directly when the pointer is over the track strip.
//! * Reads normalized per-axis metrics and visual state from a shared
//!   [`ScrollbarShared`] co-owned with the parent scroll view.
//! * Writes back drag results and page-step requests through the same
//!   shared state, which the scroll view applies at the start of the
//!   next layout pass.
//!
//! This matches Chromium's `LayoutScrollbar` model: the scrollbar is a
//! first-class hit-test entity in the tree, with its own cursor and its
//! own press handler, rather than a paint construct that the scroll
//! view services through coordinate checks.

use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use smallvec::SmallVec;

use crate::component::{
    Element, EventContext, EventHandler, EventInvalidation, EventOutcome, InputEvent, LayoutCtx,
};
use crate::composites::virtual_grid::AxisGeometryError;
use crate::gesture::PointerId;
use crate::input::{CursorStyle, MouseButton};
use crate::interaction::{ElementId, PointerSession, SessionCtx, SessionEndReason, SessionHandler};
use crate::layout::{Axis, BoxConstraints, Point, Rect, Size};
use crate::render::{BoxStyle, RenderContext};
use crate::style::Color;

use super::{ScrollDirection, ScrollbarVisibility};

/// Multiply a base color's alpha by `scale` using rounded math.
///
/// Used to compose multiple alpha contributions at the call site —
/// e.g. the fade opacity AND the animated track alpha — without
/// accumulating off-by-one drift versus a naive `base * scale` formula.
/// At `scale == 1.0` this is a no-op.
fn apply_alpha_scale(color: Color, scale: f32) -> Color {
    let a = (f32::from(color.a) * scale.clamp(0.0, 1.0))
        .round()
        .clamp(0.0, 255.0) as u8;
    color.with_alpha(a)
}

/// Which axis the scrollbar element renders / drags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrollbarOrientation {
    Vertical,
    Horizontal,
}

impl ScrollbarOrientation {
    pub(crate) const fn axis(self) -> Axis {
        match self {
            Self::Vertical => Axis::Vertical,
            Self::Horizontal => Axis::Horizontal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollbarAxisMetrics {
    can_scroll: bool,
    visible_fraction: f64,
    position_fraction: f64,
}

impl ScrollbarAxisMetrics {
    pub(crate) const FITS: Self = Self {
        can_scroll: false,
        visible_fraction: 1.0,
        position_fraction: 0.0,
    };

    pub(crate) fn new(
        can_scroll: bool,
        visible_fraction: f64,
        position_fraction: f64,
    ) -> Result<Self, AxisGeometryError> {
        if !visible_fraction.is_finite() || !position_fraction.is_finite() {
            return Err(AxisGeometryError::NonFiniteOffset);
        }
        Ok(Self {
            can_scroll,
            visible_fraction: visible_fraction.clamp(0.0, 1.0),
            position_fraction: position_fraction.clamp(0.0, 1.0),
        })
    }

    pub(crate) const fn can_scroll(self) -> bool {
        self.can_scroll
    }

    pub(crate) const fn visible_fraction(self) -> f64 {
        self.visible_fraction
    }

    pub(crate) const fn position_fraction(self) -> f64 {
        self.position_fraction
    }
}

/// Adapt the current finite pixel scroll model into the owner-facing
/// normalized metrics consumed by the scrollbar element.
pub(crate) fn axis_metrics_from_absolute(
    bounded: bool,
    offset: f32,
    viewport_extent: f32,
    content_extent: f32,
) -> ScrollbarAxisMetrics {
    if !bounded
        || !offset.is_finite()
        || !viewport_extent.is_finite()
        || !content_extent.is_finite()
        || content_extent <= 0.0
        || content_extent <= viewport_extent + 0.5
    {
        return ScrollbarAxisMetrics::FITS;
    }

    let viewport_extent = f64::from(viewport_extent);
    let content_extent = f64::from(content_extent);
    let scroll_range = content_extent - viewport_extent;
    ScrollbarAxisMetrics::new(
        true,
        viewport_extent / content_extent,
        f64::from(offset) / scroll_range,
    )
    .unwrap_or(ScrollbarAxisMetrics::FITS)
}

/// Convert a validated normalized drag request back into a finite local pixel
/// offset for owners that still use the current absolute scroll model.
pub(crate) fn absolute_offset_from_fraction(
    fraction: f64,
    viewport_extent: f32,
    content_extent: f32,
) -> Option<f32> {
    if !fraction.is_finite() || !viewport_extent.is_finite() || !content_extent.is_finite() {
        return None;
    }
    let max_offset = (f64::from(content_extent) - f64::from(viewport_extent)).max(0.0);
    if !max_offset.is_finite() || max_offset > f64::from(f32::MAX) {
        return None;
    }
    let max_offset = max_offset as f32;
    let target = fraction.clamp(0.0, 1.0) * f64::from(max_offset);
    if !target.is_finite() {
        return None;
    }
    Some((target as f32).clamp(0.0, max_offset))
}

/// State co-owned by [`super::ScrollViewElement`] and its scrollbar
/// children. Single-direction flow:
///
/// * [`super::ScrollViewElement`] is the source of truth for scroll geometry.
///   It mirrors normalized per-axis metrics plus visual state into the shared
///   struct at the top of every `layout()`.
/// * Scrollbar drag (and track-click page steps) append ordered actions to
///   `pending_actions`. The scroll owner applies and clears the batch at the
///   top of the next layout pass.
/// * `hover_axis` is set by a scrollbar child when the pointer enters or
///   moves over it and cleared by its `MouseLeft`; `drag_axis` is set and
///   cleared by the owner on its drag transitions (`BeginDrag`, `EndDrag`).
///   A removed bar gets no `MouseLeft`, so the owner clears both for its
///   axis through [`Self::release_hold`]. The owner reads them to keep the
///   bars lit and expanded; the scrollbar reads `drag_axis` to draw its
///   thumb in the drag colour and to keep its drag session.
pub(crate) struct ScrollbarShared {
    /// Owning ScrollView/VirtualGrid id. Scrollbar-child and session handlers
    /// target layout invalidation here so the parent can drain actions.
    pub layout_owner_id: Option<ElementId>,
    pub horizontal: ScrollbarAxisMetrics,
    pub vertical: ScrollbarAxisMetrics,
    pub direction: ScrollDirection,
    pub visibility: ScrollbarVisibility,
    pub opacity: f32,
    /// Current painted-strip thickness, mirrored from the scroll
    /// view's animated value. Defaults to `0.0` until the first
    /// `sync_shared_state` call writes the real value.
    pub strip_thickness: f32,
    /// Current track-fill alpha multiplier in `0..=1`, mirrored from
    /// the scroll view's animated value.
    pub track_alpha: f32,
    pub drag_axis: Option<Axis>,
    pub hover_axis: Option<Axis>,
    /// Ordered actions waiting for the owning surface's next layout pass.
    /// Press, moves, and release can all arrive in one input batch.
    pub pending_actions: SmallVec<[ScrollbarPendingAction; 4]>,
    /// Set by the scrollbar idle-fade registration when the 700 ms idle
    /// deadline passes. Consumed by `tick_scrollbar_fade` on the next
    /// layout pass to start the fade-out animator. Reset to `false` once
    /// consumed. Lives in shared state because the registration's closure
    /// has no path back to `&mut ScrollViewElement`: the closure flips
    /// this flag, and its Layout-lane firing attributes a relayout to the
    /// owning surface, whose layout reads and clears the flag.
    pub idle_fade_pending: bool,
    /// Latest deadline for the Auto scrollbar idle fade. Scroll activity
    /// moves this deadline forward in place and re-aims the one idle-fade
    /// registration, instead of registering one per input sample.
    pub idle_fade_deadline: Option<Instant>,
    /// Resolved visual style. Mirrored from [`super::ScrollViewElement`]
    /// on every layout pass so the scrollbar's `render` can read colors,
    /// corner radii, thickness, and insets in one lock.
    pub style: super::ScrollbarStyle,
}

impl Default for ScrollbarShared {
    fn default() -> Self {
        Self {
            layout_owner_id: None,
            horizontal: ScrollbarAxisMetrics::FITS,
            vertical: ScrollbarAxisMetrics::FITS,
            direction: ScrollDirection::Vertical,
            visibility: ScrollbarVisibility::Auto,
            opacity: 0.0,
            strip_thickness: 0.0,
            track_alpha: 0.0,
            drag_axis: None,
            hover_axis: None,
            pending_actions: SmallVec::new(),
            idle_fade_pending: false,
            idle_fade_deadline: None,
            style: super::ScrollbarStyle::default(),
        }
    }
}

impl ScrollbarShared {
    pub(crate) const fn metrics(&self, axis: Axis) -> ScrollbarAxisMetrics {
        match axis {
            Axis::Horizontal => self.horizontal,
            Axis::Vertical => self.vertical,
        }
    }

    /// Preserve transition ordering while coalescing only adjacent positions
    /// from the same drag axis. Begin/Page/End actions are never dropped.
    pub(crate) fn push_action(&mut self, action: ScrollbarPendingAction) {
        if let (
            Some(ScrollbarPendingAction::SetFraction {
                axis: queued_axis,
                fraction: queued_fraction,
            }),
            ScrollbarPendingAction::SetFraction { axis, fraction },
        ) = (self.pending_actions.last_mut(), action)
            && *queued_axis == axis
        {
            *queued_fraction = fraction;
            return;
        }
        self.pending_actions.push(action);
    }

    /// Queue a finite, clamped drag position while suppressing only exact
    /// equality with the mirrored position or an adjacent same-axis fraction.
    /// Every other last action is an ordering barrier.
    pub(crate) fn push_fraction_if_changed(&mut self, axis: Axis, fraction: f64) -> bool {
        if !fraction.is_finite() {
            return false;
        }
        let fraction = fraction.clamp(0.0, 1.0);
        let previous_fraction = match self.pending_actions.last() {
            None => Some(self.metrics(axis).position_fraction()),
            Some(ScrollbarPendingAction::SetFraction {
                axis: queued_axis,
                fraction,
            }) if *queued_axis == axis => Some(*fraction),
            Some(_) => None,
        };
        if previous_fraction == Some(fraction) {
            return false;
        }
        self.push_action(ScrollbarPendingAction::SetFraction { axis, fraction });
        true
    }

    pub(crate) fn take_actions(&mut self) -> SmallVec<[ScrollbarPendingAction; 4]> {
        std::mem::take(&mut self.pending_actions)
    }

    /// Release the hover and drag hold of the bar for `axis`, which its
    /// owner has just removed. Returns whether that bar was holding the
    /// scrollbars open (hovered or dragged).
    pub(crate) fn release_hold(&mut self, axis: Axis) -> bool {
        let hovered = self.hover_axis == Some(axis);
        let dragged = self.drag_axis == Some(axis);
        if hovered {
            self.hover_axis = None;
        }
        if dragged {
            self.drag_axis = None;
        }
        hovered || dragged
    }
}

/// A scrollbar-driven request that the scroll view applies on next
/// layout. Single source of truth for "user dragged / clicked / pressed
/// the bar and the scroll activity must transition."
#[derive(Debug, Clone, Copy)]
pub(crate) enum ScrollbarPendingAction {
    /// Thumb press landed; transition to
    /// [`super::ScrollActivity::ScrollbarDrag`]. The offset does NOT
    /// change on press — the drag handler's first move emits a
    /// `SetFraction` once the cursor actually moves. This variant
    /// exists separately so press-without-move still cancels in-flight
    /// momentum, matching native macOS overlay-scrollbar behavior.
    BeginDrag { axis: Axis },
    /// Drag set the normalized position to a new value (already clamped).
    /// The scroll owner converts it into its local coordinate model. Implies
    /// the active scroll activity is [`super::ScrollActivity::ScrollbarDrag`].
    SetFraction { axis: Axis, fraction: f64 },
    /// Track click above/below the thumb: scroll one viewport in the
    /// indicated direction (`-1` = back, `+1` = forward).
    PageStep { axis: Axis, direction: i32 },
    /// Drag session ended (pointer released or session canceled);
    /// return the scroll activity to [`super::ScrollActivity::Idle`].
    EndDrag { axis: Axis },
}

/// Per-axis scrollbar element.
pub struct ScrollbarElement {
    id: ElementId,
    orientation: ScrollbarOrientation,
    shared: Arc<Mutex<ScrollbarShared>>,
    cached_size: Size,
}

impl ScrollbarElement {
    fn axis_can_scroll(&self) -> bool {
        self.shared
            .lock()
            .metrics(self.orientation.axis())
            .can_scroll()
    }

    fn target_owner_layout(&self, outcome: EventOutcome) -> EventOutcome {
        self.shared
            .lock()
            .layout_owner_id
            .map_or(outcome, |id| outcome.with_layout_target(id))
    }

    /// Construct a scrollbar with an owner-provided stable identity.
    ///
    /// ScrollView and VirtualGrid use this when Auto visibility temporarily
    /// removes a bar and later restores it, so a sizing/overflow transition
    /// cannot invalidate an active drag holder.
    pub(crate) fn with_id(
        orientation: ScrollbarOrientation,
        shared: Arc<Mutex<ScrollbarShared>>,
        id: ElementId,
    ) -> Self {
        Self {
            id,
            orientation,
            shared,
            cached_size: Size::ZERO,
        }
    }

    /// Thumb bounds inside the supplied `strip` rect.
    ///
    /// Returns `None` when the axis cannot scroll (content fits
    /// viewport). The strip already encodes the current animated
    /// thickness — the thumb occupies the full strip cross-axis and
    /// sizes its primary axis from the visible / content ratio.
    fn thumb_bounds_local_in_strip(&self, strip: Rect) -> Option<Rect> {
        let shared = self.shared.lock();
        let min_length = shared.style.min_thumb_length;
        let metrics = shared.metrics(self.orientation.axis());
        if !metrics.can_scroll() {
            return None;
        }
        // The constructor validates and clamps both fractions to finite
        // `[0, 1]`, so narrowing into viewport-local f32 geometry is safe.
        let visible_fraction = metrics.visible_fraction() as f32;
        let position_fraction = metrics.position_fraction() as f32;
        match self.orientation {
            ScrollbarOrientation::Vertical => {
                let thumb_height = (strip.height() * visible_fraction).max(min_length);
                let thumb_y = strip.top() + position_fraction * (strip.height() - thumb_height);
                Some(Rect::from_xywh(
                    strip.left(),
                    thumb_y,
                    strip.width(),
                    thumb_height,
                ))
            }
            ScrollbarOrientation::Horizontal => {
                let thumb_width = (strip.width() * visible_fraction).max(min_length);
                let thumb_x = strip.left() + position_fraction * (strip.width() - thumb_width);
                Some(Rect::from_xywh(
                    thumb_x,
                    strip.top(),
                    thumb_width,
                    strip.height(),
                ))
            }
        }
    }

    /// Compute the new clamped normalized position when the user drags the
    /// thumb with the given grab offset. `track_bounds` and `cursor` are in
    /// window coordinates. The minimum thumb length comes from the live
    /// [`ScrollbarStyle`] so a theme change mid-drag stays consistent with the
    /// painted thumb.
    pub(crate) fn compute_drag_fraction(
        &self,
        track_bounds: Rect,
        grab_offset: f32,
        cursor: Point,
    ) -> Option<f64> {
        let shared = self.shared.lock();
        let min_length = shared.style.min_thumb_length;
        let metrics = shared.metrics(self.orientation.axis());
        if !metrics.can_scroll() {
            return None;
        }
        let visible_fraction = metrics.visible_fraction() as f32;
        let (track_start, track_extent, cursor_position) = match self.orientation {
            ScrollbarOrientation::Vertical => (track_bounds.top(), track_bounds.height(), cursor.y),
            ScrollbarOrientation::Horizontal => {
                (track_bounds.left(), track_bounds.width(), cursor.x)
            }
        };
        let thumb_extent = (track_extent * visible_fraction).max(min_length);
        let travel = track_extent - thumb_extent;
        if !travel.is_finite() || travel <= 0.0 {
            return None;
        }
        let new_thumb_start =
            (cursor_position - grab_offset).clamp(track_start, track_start + travel);
        let fraction = f64::from((new_thumb_start - track_start) / travel);
        fraction.is_finite().then(|| fraction.clamp(0.0, 1.0))
    }

    /// Strip rect inside this element's slot, sized to the current
    /// animated `strip_thickness`. Vertical strips align to the right
    /// edge of the slot; horizontal strips align to the bottom. The
    /// outer slot is sized to `style.thickness_expanded` so there's a
    /// gap on the inner edge while the strip is at rest; clicks in
    /// that gap are ignored by the press path (they still trigger
    /// hover via the slot's hit-test bounds).
    fn strip_rect(&self, bounds: Rect) -> Rect {
        let strip_thickness = self.shared.lock().strip_thickness.max(0.0);
        match self.orientation {
            ScrollbarOrientation::Vertical => Rect::from_xywh(
                bounds.right() - strip_thickness,
                bounds.top(),
                strip_thickness,
                bounds.height(),
            ),
            ScrollbarOrientation::Horizontal => Rect::from_xywh(
                bounds.left(),
                bounds.bottom() - strip_thickness,
                bounds.width(),
                strip_thickness,
            ),
        }
    }

    fn handle_press(&mut self, cursor: Point, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let strip = self.strip_rect(bounds);
        // Clicks in the outer slot-gap (between the painted strip and
        // the slot's inner edge) only trigger hover, not press.
        if !strip.contains(cursor) {
            return EventOutcome::ignored();
        }
        let Some(thumb) = self.thumb_bounds_local_in_strip(strip) else {
            return EventOutcome::ignored();
        };
        let axis = self.orientation.axis();
        if thumb.contains(cursor) {
            // Thumb press → start drag session. Signal the parent via
            // a BeginDrag pending action: it transitions the activity
            // to ScrollbarDrag, which cancels any in-flight momentum.
            // We do NOT clear drag_axis here — the parent's
            // set_activity sets it on the transition so the visual
            // state stays consistent.
            let grab_offset = match self.orientation {
                ScrollbarOrientation::Vertical => cursor.y - thumb.top(),
                ScrollbarOrientation::Horizontal => cursor.x - thumb.left(),
            };
            if !ctx.request_session(
                PointerSession::exclusive(
                    PointerId::mouse_button(MouseButton::Left),
                    self.id,
                    cursor,
                    Box::new(ScrollbarDragHandler {
                        axis,
                        grab_offset,
                        shared: Arc::clone(&self.shared),
                    }),
                )
                .with_cursor_lock(CursorStyle::Default),
            ) {
                return EventOutcome::ignored();
            }
            self.shared
                .lock()
                .push_action(ScrollbarPendingAction::BeginDrag { axis });
            return self.target_owner_layout(
                EventOutcome::handled().with_invalidation(EventInvalidation::LAYOUT),
            );
        }
        // Track click above/below the thumb — page step.
        let direction = match self.orientation {
            ScrollbarOrientation::Vertical => {
                if cursor.y < thumb.top() {
                    -1
                } else {
                    1
                }
            }
            ScrollbarOrientation::Horizontal => {
                if cursor.x < thumb.left() {
                    -1
                } else {
                    1
                }
            }
        };
        self.shared
            .lock()
            .push_action(ScrollbarPendingAction::PageStep { axis, direction });
        self.target_owner_layout(EventOutcome::layout())
    }
}

impl Element for ScrollbarElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // The parent ScrollViewElement proposes a track-sized strip; we
        // honor it exactly. `resolve_dim` (Exact/AtMost → value, Unconstrained
        // → 0) maps to "bounded axis takes its max, unbounded collapses to 0".
        let size = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                0.0
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                0.0
            },
        );
        self.cached_size = size;
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if !self.axis_can_scroll() {
            return;
        }
        let axis = self.orientation.axis();
        let (opacity, drag, strip_thickness, track_alpha, style) = {
            let shared = self.shared.lock();
            (
                shared.opacity,
                shared.drag_axis == Some(axis),
                shared.strip_thickness.max(0.0),
                shared.track_alpha.clamp(0.0, 1.0),
                shared.style.clone(),
            )
        };
        if opacity <= f32::EPSILON || strip_thickness <= f32::EPSILON {
            return;
        }
        let bounds = Rect::new(Point::ZERO, size);
        // Right-align vertical strips and bottom-align horizontal so
        // the painted strip stays flush to the content edge while it
        // animates inward toward the slot's interior.
        let strip = match self.orientation {
            ScrollbarOrientation::Vertical => Rect::from_xywh(
                bounds.right() - strip_thickness,
                bounds.top(),
                strip_thickness,
                bounds.height(),
            ),
            ScrollbarOrientation::Horizontal => Rect::from_xywh(
                bounds.left(),
                bounds.bottom() - strip_thickness,
                bounds.width(),
                strip_thickness,
            ),
        };

        // Track: `track_color_active` scaled by the animated alpha, lit at
        // once on hover and eased back to 0 when the pointer leaves.
        // Compose with the fade opacity so the bar disappears entirely
        // when idle.
        if style.track_visible && track_alpha > f32::EPSILON {
            let track_color = apply_alpha_scale(style.track_active_color(), track_alpha * opacity);
            let track_style = BoxStyle::new()
                .fill(track_color)
                .corner_radii(style.track_corner_radii);
            ctx.draw_rect(strip, &track_style);
        }

        if let Some(thumb_rect) = self.thumb_bounds_local_in_strip(strip) {
            // `thumb_inset` shrinks only the visible thumb. The hit-test
            // hot-zone stays at the (larger) slot bounds, so the
            // cursor can still grab the thumb anywhere across the
            // entire slot — matching macOS overlay behavior.
            let visible_thumb = thumb_rect.inset(style.thumb_inset);
            if visible_thumb.width() > 0.0 && visible_thumb.height() > 0.0 {
                let thumb_color = apply_alpha_scale(style.resolved_thumb_color(drag), opacity);
                let mut thumb_style = BoxStyle::new()
                    .fill(thumb_color)
                    .corner_radii(style.thumb_corner_radii);
                if let Some(stroke) = style.thumb_stroke {
                    thumb_style = thumb_style.stroke(stroke);
                }
                ctx.draw_rect(visible_thumb, &thumb_style);
            }
        }
    }

    fn retains_pointer_session(&self) -> bool {
        self.shared.lock().drag_axis == Some(self.orientation.axis())
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn participates_in_hit_testing(&self) -> bool {
        self.axis_can_scroll()
    }

    fn cursor_style_at(&self, _local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        // System arrow over the scrollbar — matches Chromium / AppKit /
        // Windows. Even when the cursor is over interactive content
        // beneath (rows in a popup, etc.), the scrollbar wins because
        // hit-test resolves to it.
        Some(CursorStyle::Default)
    }

    fn children(&self) -> &[crate::component::ElementNode] {
        &[]
    }

    fn children_mut(&mut self) -> &mut [crate::component::ElementNode] {
        &mut []
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &[]
    }
}

impl EventHandler for ScrollbarElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: true,
                x,
                y,
                ..
            } => self.handle_press(Point::new(*x, *y), ctx, bounds),
            InputEvent::MouseMoved { .. } | InputEvent::PointerEntered { .. } => {
                let axis = self.orientation.axis();
                let mut shared = self.shared.lock();
                if shared.hover_axis != Some(axis) {
                    shared.hover_axis = Some(axis);
                    // LAYOUT so ScrollViewElement::layout reads the new
                    // hover state and drives the opacity pulse — without
                    // a layout pass, the bar would stay at the previous
                    // opacity (often 0) and render nothing despite being
                    // hovered.
                    drop(shared);
                    self.target_owner_layout(EventOutcome::layout())
                } else {
                    EventOutcome::ignored()
                }
            }
            InputEvent::MouseLeft { .. } => {
                let axis = self.orientation.axis();
                let mut shared = self.shared.lock();
                if shared.hover_axis == Some(axis) {
                    shared.hover_axis = None;
                    drop(shared);
                    self.target_owner_layout(EventOutcome::layout())
                } else {
                    EventOutcome::ignored()
                }
            }
            _ => EventOutcome::ignored(),
        }
    }
}

/// Per-pointer drag session driving a scrollbar.
///
/// Lives on `InteractionState` (host-owned), so it survives rebuilds /
/// replacements of the scrollbar element. The math reads the live
/// shared scroll state and appends the resulting fraction to
/// `pending_actions`; the scroll owner applies the batch on the next layout
/// pass.
pub struct ScrollbarDragHandler {
    /// Axis this handler updates and ends for the drag lifetime.
    pub(crate) axis: Axis,
    pub(crate) grab_offset: f32,
    pub(crate) shared: Arc<Mutex<ScrollbarShared>>,
}

impl SessionHandler for ScrollbarDragHandler {
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        let cursor = ctx.cursor();
        let Some((scrollbar, bounds)) = ctx.holder_mut::<ScrollbarElement>() else {
            return;
        };
        let Some(new_fraction) = scrollbar.compute_drag_fraction(bounds, self.grab_offset, cursor)
        else {
            return;
        };
        let mut shared = scrollbar.shared.lock();
        if !shared.push_fraction_if_changed(self.axis, new_fraction) {
            return;
        }
        // `drag_axis` is owned by the parent's set_activity transition
        // (entered via BeginDrag on press), so on_move doesn't write
        // it directly. The activity is already ScrollbarDrag here.
        drop(shared);
        // Flutter's `ScrollPosition.setPixels` calls `notifyListeners()`
        // on every value change (`scroll_position.dart:366-401`); the
        // equivalent here is asking the dispatcher for a full
        // layout-and-paint pass so the parent scroll view picks up the
        // pending fraction action. `HIT_TEST` alone leaves the offset
        // application gated on coincidental layout passes from other
        // animations — the source of the "jumpy scrollbar drag" regression.
        ctx.invalidate(EventInvalidation::LAYOUT.union(EventInvalidation::PAINT));
        let layout_owner_id = self.shared.lock().layout_owner_id;
        if let Some(id) = layout_owner_id {
            ctx.invalidate_layout_target(id);
        }
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {
        // Signal the parent to transition the activity back to Idle.
        // The parent's set_activity clears drag_axis on that
        // transition; we don't touch it directly.
        self.shared
            .lock()
            .push_action(ScrollbarPendingAction::EndDrag { axis: self.axis });
        ctx.invalidate(EventInvalidation::LAYOUT);
        let layout_owner_id = self.shared.lock().layout_owner_id;
        if let Some(id) = layout_owner_id {
            ctx.invalidate_layout_target(id);
        }
    }
}
