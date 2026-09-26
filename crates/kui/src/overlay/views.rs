//! Overlay view wrappers.
//!
//! These views wrap other views to add overlay behavior:
//! - [`Tooltip`] - Shows a tooltip on hover
//! - [`Popup`] - Shows content in a popup anchored to this view
//! - [`Modal`] - Shows modal dialog content in the unified overlay layer

use crate::component::ElementNode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::component::primitives::TextView;
use crate::component::retained::RetainedRemovals;
use crate::component::{
    AnyView, BuildContext, DirtyFlags, Element, EventHandler, EventInvalidation, LayoutCtx,
    Lifecycle, OverlayProvider, OverlayProviderRegistry, View,
};
use crate::frame::{Activity, ControlFlow, Lane};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, CornerRadii, EdgeInsets, Point, Rect, Size, Transform2D};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};
use crate::reconciler::Reconciler;
use crate::render::{BoxStyle, RenderContext};
use crate::scheduler::{FrameRegistration, SchedulerBinding};
use crate::state::Binding;
use crate::style::{Color, Shadow, Stroke};

use super::callout::CalloutStyle;
use super::route::{BarrierBehavior, FocusScopeBehavior, OverlayRoute};
use super::types::{
    OverlayDismissCallback, OverlayRequest, OverlayRequestKey, OverlayViewFactory, Placement,
    PopupWidth,
};

const DEFAULT_TOOLTIP_DELAY: Duration = Duration::from_millis(500);
const DEFAULT_TOOLTIP_PADDING_X: f32 = 8.0;
const DEFAULT_TOOLTIP_PADDING_Y: f32 = 5.0;
const DEFAULT_TOOLTIP_RADIUS: f32 = 4.0;
const DEFAULT_TOOLTIP_FONT_SIZE: f32 = 12.0;
const DEFAULT_TOOLTIP_BACKGROUND: Color = Color::rgba(24, 24, 27, 242);
const DEFAULT_TOOLTIP_STROKE: Color = Color::rgba(255, 255, 255, 31);
const DEFAULT_TOOLTIP_SHADOW: Color = Color::rgba(0, 0, 0, 96);
/// Offset of a follow-cursor tooltip from the pointer hot-spot, so the
/// overlay clears the cursor instead of sitting directly under it.
const FOLLOW_CURSOR_OFFSET: (f32, f32) = (10.0, 12.0);

/// A view that shows tooltip content while hovered.
///
/// The tooltip is positioned relative to this view's bounds. Use
/// [`Tooltip::new`] for ordinary text tooltips and [`Tooltip::new_view`] for
/// arbitrary KUI tooltip content.
///
/// # Example
///
/// ```ignore
/// use kui::overlay::Tooltip;
///
/// TextView::new("Hover me")
///     .tooltip("This is help text")
///     .delay(Duration::from_millis(250))
/// ```
pub struct Tooltip<V> {
    /// The wrapped view.
    content: V,
    /// Factory that builds tooltip content views on demand.
    tooltip_factory: OverlayViewFactory,
    /// Plain-text content, when this tooltip was created from text.
    text: Option<String>,
    /// Where to position the tooltip.
    placement: Placement,
    /// Delay before showing the tooltip.
    delay: Duration,
    /// How the tooltip is bounded horizontally during measurement.
    popup_width: PopupWidth,
    /// When set, the tooltip tracks the pointer instead of anchoring to the host.
    follow_cursor: bool,
}

impl<V> Tooltip<V> {
    /// Create a new tooltip wrapper.
    pub fn new(content: V, text: impl Into<String>) -> Self {
        let text = text.into();
        let factory_text = text.clone();
        Self::new_view(content, move || {
            DefaultTooltipText::new(factory_text.clone())
        })
        .with_text_metadata(text)
    }

    /// Create a new tooltip wrapper whose tooltip content is any KUI view.
    pub fn new_view<F, T>(content: V, tooltip_content: F) -> Self
    where
        F: Fn() -> T + Send + Sync + 'static,
        T: View + 'static,
    {
        let tooltip_factory: OverlayViewFactory =
            Arc::new(move || Box::new(tooltip_content()) as Box<dyn AnyView>);
        Self {
            content,
            tooltip_factory,
            text: None,
            placement: Placement::Top,
            delay: DEFAULT_TOOLTIP_DELAY,
            popup_width: PopupWidth::Window,
            follow_cursor: false,
        }
    }

    /// Set the tooltip placement.
    #[must_use]
    pub fn placement(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self
    }

    /// Set how the tooltip is bounded horizontally during measurement.
    /// Affects what `.fill_width()` resolves to inside the tooltip
    /// content. Defaults to `PopupWidth::Window`.
    #[must_use]
    pub fn popup_width(mut self, width: PopupWidth) -> Self {
        self.popup_width = width;
        self
    }

    /// Set the delay before this tooltip appears.
    ///
    /// This is stored per tooltip wrapper, so each element can choose its own
    /// hover dwell time.
    #[must_use]
    pub fn show_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Set the delay before this tooltip appears.
    ///
    /// Alias for [`Self::show_delay`].
    #[must_use]
    pub fn delay(self, delay: Duration) -> Self {
        self.show_delay(delay)
    }

    /// Track the mouse cursor while hovered instead of anchoring to the host
    /// element. The overlay is positioned at the live pointer (offset slightly
    /// so it clears the cursor) and snaps to each new position without the
    /// usual reposition easing. Pair with `.cursor(CursorStyle::Help)` on the
    /// host for a "why is this disabled?" affordance.
    ///
    /// Note: a follow-cursor tooltip becomes an active hit-test target over its
    /// host, so it absorbs clicks when wrapping non-interactive content (intended
    /// for disabled affordances); interactive children still receive their clicks.
    #[must_use]
    pub fn follow_cursor(mut self) -> Self {
        self.follow_cursor = true;
        self
    }

    fn with_text_metadata(mut self, text: String) -> Self {
        self.text = Some(text);
        self
    }
}

/// Element for a tooltip wrapper.
pub struct TooltipElement {
    /// Stable hit-test target for passive tooltip anchors.
    id: crate::interaction::ElementId,
    /// The wrapped element.
    child: ElementNode,
    child_bounds: Rect,
    anchor_bounds: Rect,
    /// Stable declarative request key for this tooltip instance.
    request_key: OverlayRequestKey,
    /// Content generation stamped onto emitted requests (audit C-019).
    /// Bumped on every provider rebuild — the factory may capture fresh
    /// state — so the overlay sync runs the full fresh-props reconcile
    /// only across a generation change; pointer-move re-emits (kind
    /// drift, no rebuild) take the presentation-only path.
    content_generation: u64,
    /// Factory that builds tooltip content views on demand.
    tooltip_factory: OverlayViewFactory,
    /// Plain-text content, when this tooltip was created from text.
    text: Option<String>,
    /// Where to position the tooltip.
    placement: Placement,
    /// Delay before showing the tooltip.
    delay: Duration,
    /// How the tooltip is bounded horizontally during measurement.
    popup_width: PopupWidth,
    /// Whether this tooltip tracks the pointer (set via `Tooltip::follow_cursor`).
    follow_cursor: bool,
    /// Gate driven by an owning element (e.g. [`TruncatingTextElement`]): when
    /// `false`, the tooltip emits no overlay and arms no hover-delay timer, so
    /// it does zero work. Defaults to `true` so a plain `Tooltip` always shows.
    /// See [`Self::set_armed`].
    armed: bool,
    /// Last observed window-space pointer position (only meaningful when
    /// `follow_cursor`); drives the `Placement::Point` request.
    pointer: Point,
    /// Current hover state.
    hovered: bool,
    /// `true` once the hover-delay has elapsed for the current hover.
    /// Flipped by the dwell registration once the frame clock passes
    /// `delay`; flipped back to `false` when the hover ends. Shared with the
    /// registration's closure through an [`Arc`] so it can write without
    /// holding `&mut self`.
    delay_elapsed: Arc<AtomicBool>,
    /// The hover-dwell registration; dropping it cancels the dwell. That is
    /// exactly what we want when the pointer leaves or `set_hovered` is
    /// called again. Empty when no hover is currently in flight.
    delay_task: Option<FrameRegistration>,
    /// Scheduler binding captured at mount. The dwell registers on it, and
    /// a follow-cursor move requests a Rebuild frame from it so the overlay
    /// host reconciles. `None` before mount; tests construct the element via
    /// `build` and then either go through `on_mount` or flip `delay_elapsed`
    /// directly.
    scheduler: Option<Arc<SchedulerBinding>>,
    /// Clone-shared tree-clean overlay-sync signal captured at mount.
    overlay_registry: Option<OverlayProviderRegistry>,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl<V: View> View for Tooltip<V> {
    type Element = TooltipElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        TooltipElement {
            id: crate::interaction::ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: Rect::ZERO,
            anchor_bounds: Rect::ZERO,
            request_key: OverlayRequestKey::new(),
            content_generation: 0,
            tooltip_factory: self.tooltip_factory.clone(),
            text: self.text.clone(),
            placement: self.placement,
            delay: self.delay,
            popup_width: self.popup_width,
            follow_cursor: self.follow_cursor,
            armed: true,
            pointer: Point::ZERO,
            hovered: false,
            delay_elapsed: Arc::new(AtomicBool::new(false)),
            delay_task: None,
            scheduler: None,
            overlay_registry: None,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): tooltip config is
    /// content-level; the anchored content's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let text_changed = element.text != self.text;
        let placement_changed = element.placement != self.placement;
        let delay_changed = element.delay != self.delay;
        let popup_width_changed = element.popup_width != self.popup_width;
        let follow_changed = element.follow_cursor != self.follow_cursor;
        // Audit C-019: the replaced factory may capture fresh state, so
        // re-emitted requests must cross the sync's generation gate.
        element.content_generation = element.content_generation.wrapping_add(1);
        element.tooltip_factory = self.tooltip_factory.clone();
        element.text = self.text.clone();
        element.placement = self.placement;
        element.delay = self.delay;
        element.popup_width = self.popup_width;
        element.follow_cursor = self.follow_cursor;

        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.content, element.child.as_mut(), ctx);
        let child_outcome = if type_matched {
            child_outcome
        } else {
            let old = std::mem::replace(&mut element.child, self.content.build_any(ctx));
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };
        element.dirty.clear_rebuild();

        let own = if text_changed
            || placement_changed
            || delay_changed
            || popup_width_changed
            || follow_changed
        {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

impl Element for TooltipElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: forward our constraints to the child, adopt its
        // size, and record the child's full-bleed LOCAL bounds.
        //
        // Single-pass layout records the anchor's LOCAL rect. The request also
        // carries this provider's ElementId; the container's post-layout
        // overlay refresh resolves that id through the current tree and
        // translates the local rect to its absolute window position.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        let own = constraints.constrain(size);
        self.child_bounds = Rect::new(Point::ZERO, own);
        self.anchor_bounds = self.child_bounds;
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render_culled(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn as_overlay_provider(&self) -> Option<&dyn OverlayProvider> {
        Some(self)
    }

    fn as_overlay_provider_mut(&mut self) -> Option<&mut dyn OverlayProvider> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn element_id(&self) -> crate::interaction::ElementId {
        self.id
    }

    fn participates_in_passive_hover_hit_testing(&self) -> bool {
        true
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl OverlayProvider for TooltipElement {
    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>) {
        if !self.should_show() {
            return;
        }

        let (kind, anchor_element) = if self.follow_cursor {
            // Position at the live pointer (offset so it clears the cursor).
            // `Placement::Point` returns the point verbatim, in window space,
            // so no post-layout anchor rewrite is wanted (`anchor_element: None`).
            let point = Point::new(
                self.pointer.x + FOLLOW_CURSOR_OFFSET.0,
                self.pointer.y + FOLLOW_CURSOR_OFFSET.1,
            );
            (
                crate::overlay::OverlayKind::Tooltip {
                    anchor: Rect::new(self.pointer, Size::ZERO),
                    placement: crate::overlay::Placement::Point(point),
                    delay: self.delay,
                    width: self.popup_width,
                    callout: None,
                    follow_cursor: true,
                },
                None,
            )
        } else {
            (
                crate::overlay::OverlayKind::tooltip_with_width(
                    self.anchor_bounds,
                    self.placement,
                    self.delay,
                    self.popup_width,
                ),
                // Resolve the absolute anchor post-layout (single-pass `layout`
                // captured only the LOCAL rect into `anchor_bounds`).
                Some(self.id),
            )
        };

        requests.push(OverlayRequest {
            key: self.request_key,
            kind,
            view_factory: self.tooltip_factory.clone(),
            barrier: BarrierBehavior::None,
            focus_scope: FocusScopeBehavior::Inherit,
            dismiss_on_outside_press: false,
            dismiss_on_escape: false,
            on_dismiss: None,
            on_pop_attempt: None,
            focus_region_of: None,
            anchor_element,
            content_generation: self.content_generation,
        });
    }
}

impl TooltipElement {
    /// Get the tooltip text when this tooltip was created from text.
    #[inline]
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// Get the tooltip placement.
    #[inline]
    pub fn placement(&self) -> Placement {
        self.placement
    }

    /// Get the tooltip delay.
    #[inline]
    pub fn delay(&self) -> Duration {
        self.delay
    }

    /// Check if currently hovered.
    #[inline]
    pub fn is_hovered(&self) -> bool {
        self.hovered
    }

    /// Set whether the host element gates this tooltip on. While `armed` is
    /// `false` the tooltip emits no overlay (`should_show` checks the gate)
    /// and a hover enter starts no delay timer, so a non-truncated label does
    /// no tooltip work.
    ///
    /// The gate is deliberately NON-DESTRUCTIVE: `hovered` mirrors the hover
    /// trackers, which are edge-triggered on element id and never re-deliver
    /// `PointerEntered` while the pointer stays inside the same element, so
    /// disarming must not touch `hovered` or the in-flight dwell. A disarm
    /// that wiped them would strand the element hovered-in-tracker but
    /// not-hovered-in-element, unrecoverable until a genuine leave +
    /// re-enter. Such disarm→rearm round trips are ROUTINE, not exceptional:
    /// a gating owner ([`TruncatingTextElement`]) re-gates on every
    /// bounded-width layout, and a `.fill_width()` child inside nested flex
    /// stacks is re-laid at a bounded probe width equal to its own intrinsic
    /// width — at which the text "fits" — during relevant main/user-tree
    /// layout. Historically, a separate coarse full relayout exposed the
    /// disarm→rearm regression; tooltip insertion itself now stays on the
    /// scoped overlay layout island and does not relayout the trigger tree.
    ///
    /// Arming under a pointer that is already inside begins the dwell here,
    /// because the trackers will not re-enter an element whose topmost id is
    /// unchanged (a label becoming truncated under the pointer must still
    /// gain its tooltip).
    ///
    /// Returns `true` only when the flip is OBSERVABLE — it changed
    /// `should_show()` — so the caller schedules a reconcile frame. This is a
    /// performance contract, not a convenience: the disarm→rearm round trip
    /// runs on every full relayout for every truncated cell, and on the
    /// (typical) unhovered cell it changes nothing — reporting those flips
    /// would schedule 2N wasted wake-ups per relayout for a table of N
    /// truncated subtitles. A dwell begun here with a nonzero delay needs no
    /// immediate frame either: the dwell registration's firing is its frame.
    pub(crate) fn set_armed(&mut self, armed: bool) -> bool {
        if self.armed == armed {
            return false;
        }
        let shown_before = self.should_show();
        self.armed = armed;
        if armed
            && self.hovered
            && !self.delay_elapsed.load(Ordering::Relaxed)
            && self.delay_task.is_none()
        {
            self.begin_dwell();
        }
        let changed = shown_before != self.should_show();
        if changed {
            self.request_overlay_sync();
        }
        changed
    }

    /// Whether this tooltip is currently armed (allowed to show).
    #[inline]
    pub(crate) fn is_armed(&self) -> bool {
        self.armed
    }

    fn set_hovered(&mut self, hovered: bool) -> crate::component::EventOutcome {
        if self.hovered == hovered {
            return crate::component::EventOutcome::ignored();
        }

        // `hovered` is tracked even while disarmed — it mirrors the hover
        // trackers, which are edge-triggered on element id and will not
        // re-deliver `PointerEntered` while the pointer stays inside. Only
        // the dwell (the actual tooltip work) is gated on `armed`, so a
        // non-truncated label still does no timer/overlay work; if the gate
        // arms later under the same pointer (a label becoming truncated at
        // layout time), `set_armed` begins the dwell from this flag.
        let shown_before = self.should_show();
        self.hovered = hovered;
        // Dropping the previous dwell registration cancels it, so a
        // mouse-out before the delay elapses won't later flash the
        // tooltip up. A subsequent re-hover registers a fresh dwell.
        self.delay_task = None;
        if hovered && self.armed {
            self.begin_dwell();
        } else {
            self.delay_elapsed.store(false, Ordering::Relaxed);
        }
        let shown_after = self.should_show();
        if shown_before == shown_after {
            return crate::component::EventOutcome::ignored();
        }
        self.request_overlay_sync();
        crate::component::EventOutcome::redraw()
    }

    /// Begin the hover dwell for the current hover: a zero delay is satisfied
    /// immediately; otherwise register the one-shot dwell that flips
    /// `delay_elapsed` once the frame clock passes the delay. Callers
    /// guarantee `armed && hovered`.
    fn begin_dwell(&mut self) {
        if self.delay.is_zero() {
            self.delay_elapsed.store(true, Ordering::Relaxed);
        } else {
            self.delay_elapsed.store(false, Ordering::Relaxed);
            if let Some(scheduler) = &self.scheduler {
                let flag = Arc::clone(&self.delay_elapsed);
                let overlay_registry = self.overlay_registry.clone();
                let delay = self.delay;
                let mut deadline: Option<Instant> = None;
                // A Rebuild-lane dwell registration. The first firing anchors
                // the deadline at its frame's start (`FrameInfo::now`), then
                // the registration parks until the deadline. The firing in
                // the frame that starts at the deadline, which may be
                // mid-slot, shows the tooltip, and it is the frame's demand.
                // A delay the clock cannot represent (`Duration::MAX`) never
                // elapses: the anchoring firing stops the dwell instead of
                // overflowing `Instant + Duration`.
                let registration =
                    scheduler.on_frame(Lane::Rebuild, Activity::Essential, None, move |info| {
                        let due = match deadline {
                            Some(due) => due,
                            None => match info.now.checked_add(delay) {
                                Some(due) => *deadline.insert(due),
                                None => return ControlFlow::Break,
                            },
                        };
                        if info.now < due {
                            return ControlFlow::WaitUntil(due);
                        }
                        flag.store(true, Ordering::Relaxed);
                        if let Some(registry) = &overlay_registry {
                            registry.request_sync();
                        }
                        ControlFlow::Break
                    });
                self.delay_task = Some(registration);
            }
        }
    }

    fn should_show(&self) -> bool {
        self.armed && self.hovered && self.delay_elapsed.load(Ordering::Relaxed)
    }

    fn request_overlay_sync(&self) {
        if let Some(registry) = &self.overlay_registry {
            registry.request_sync();
        }
    }

    /// Update the tracked pointer for a follow-cursor tooltip. Returns paint
    /// invalidation (and schedules a frame so the overlay re-collects at the
    /// new point) only when the position actually changed while showing.
    fn on_pointer_move(&mut self, x: f32, y: f32) -> EventInvalidation {
        if !self.follow_cursor {
            return EventInvalidation::NONE;
        }
        let next = Point::new(x, y);
        if self.pointer == next {
            return EventInvalidation::NONE;
        }
        self.pointer = next;
        if self.should_show() {
            self.request_overlay_sync();
            if let Some(scheduler) = &self.scheduler {
                scheduler.request_frame(Lane::Rebuild);
            }
            EventInvalidation::PAINT
        } else {
            EventInvalidation::NONE
        }
    }

    fn absolute_child_bounds(&self, bounds: Rect) -> Rect {
        Rect::new(
            Point::new(
                bounds.origin.x + self.child_bounds.origin.x,
                bounds.origin.y + self.child_bounds.origin.y,
            ),
            self.child_bounds.size,
        )
    }
}

struct DefaultTooltipText {
    text: String,
}

impl DefaultTooltipText {
    fn new(text: String) -> Self {
        Self { text }
    }
}

impl View for DefaultTooltipText {
    type Element = DefaultTooltipTextElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        DefaultTooltipTextElement {
            id: ElementId::new(),
            child: TextView::new(self.text.clone())
                .font_size(DEFAULT_TOOLTIP_FONT_SIZE)
                .color(Color::WHITE)
                .truncate()
                .build_any(ctx),
            child_bounds: Rect::ZERO,
            text: self.text.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): the inner text view's
    /// outcome passes through; a type switch is structural.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let changed = element.text != self.text;
        element.text = self.text.clone();
        let text_view = TextView::new(self.text.clone())
            .font_size(DEFAULT_TOOLTIP_FONT_SIZE)
            .color(Color::WHITE)
            .truncate();
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&text_view, element.child.as_mut(), ctx);
        let child_outcome = if type_matched {
            child_outcome
        } else {
            element.child = text_view.build_any(ctx);
            RebuildOutcome::StructureChanged
        };
        element.dirty.clear_rebuild();
        let own = if changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

struct DefaultTooltipTextElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    text: String,
    dirty: DirtyFlags,
}

impl Element for DefaultTooltipTextElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Padding-like wrapper: deflate the constraints by the symmetric
        // tooltip padding, lay out the child, position it at the inset offset,
        // and add the padding back. `EdgeInsets::symmetric(PADDING_X, PADDING_Y)`
        // reproduces the old `shrink(PADDING_X * 2, PADDING_Y * 2)` because
        // `horizontal()`/`vertical()` double the per-side value.
        let insets = EdgeInsets::symmetric(DEFAULT_TOOLTIP_PADDING_X, DEFAULT_TOOLTIP_PADDING_Y);
        let child_constraints = constraints.deflate(insets);
        let child_size = ctx.layout_child(&mut self.child, child_constraints, true);

        let own = constraints.constrain(child_size.expand(insets));
        self.child_bounds = Rect::from_xywh(
            DEFAULT_TOOLTIP_PADDING_X,
            DEFAULT_TOOLTIP_PADDING_Y,
            child_size.width,
            child_size.height,
        );
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let bounds = Rect::new(Point::ZERO, size);
        let style = BoxStyle::new()
            .fill(DEFAULT_TOOLTIP_BACKGROUND)
            .stroke(Stroke::new(DEFAULT_TOOLTIP_STROKE, 1.0))
            .corner_radii(CornerRadii::all(DEFAULT_TOOLTIP_RADIUS))
            .shadow(Shadow::new(0.0, 4.0, 12.0, DEFAULT_TOOLTIP_SHADOW));
        ctx.draw_rect(bounds, &style);
        ctx.push_transform(Transform2D::from_translation(self.child_bounds.origin));
        self.child.render_culled(ctx, self.child_bounds.size);
        ctx.pop_transform();
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

/// A view that shows a popup when triggered.
///
/// The popup is positioned relative to this view's bounds.
///
/// # Example
///
/// ```ignore
/// use kui::overlay::Popup;
/// use kui::state::State;
///
/// let show_popup = State::new(false);
///
/// Button::text("Menu")
///     .popup(&show_popup, Placement::BottomStart, || {
///         VStack::new((
///             Button::text("Option 1"),
///             Button::text("Option 2"),
///         ))
///     })
/// ```
pub struct Popup<V> {
    /// The anchor view.
    anchor: V,
    /// Factory that builds popup content views on demand.
    popup_factory: OverlayViewFactory,
    /// Where to position the popup.
    placement: Placement,
    /// How the popup is bounded horizontally during measurement.
    popup_width: PopupWidth,
    /// Whether the popup is currently shown.
    is_shown: bool,
    /// Optional retained source for binding-driven visibility.
    visibility_binding: Option<Binding<bool>>,
    /// Whether clicking outside the popup dismisses it.
    dismiss_on_outside_click: bool,
    /// Whether `Esc` dismisses the popup.
    dismiss_on_escape: bool,
    /// Optional callback invoked when the popup is dismissed.
    on_dismiss: Option<OverlayDismissCallback>,
    /// Optional pop-intercept callback. Returning
    /// [`PopDecision::Veto`](crate::overlay::PopDecision) keeps the
    /// popup mounted; the caller takes responsibility for any
    /// follow-up UI.
    on_pop_attempt: Option<super::types::OverlayPopAttemptCallback>,
    /// Optional [`FocusState`] this popup attaches to as a focus
    /// region. While the popup is mounted *and* the focus state is
    /// focused, presses inside the popup's content count as "inside"
    /// for the focused element's `blur_on_outside_press` observer.
    attaches_focus: Option<crate::state::FocusState>,
    /// Opt-in callout (beak/notch) styling. `None` ⇒ plain anchored overlay.
    callout: Option<CalloutStyle>,
}

impl<V> Popup<V> {
    /// Create a new popup wrapper.
    pub fn new<F, C>(anchor: V, is_shown: bool, popup_content: F) -> Self
    where
        F: Fn() -> C + Send + Sync + 'static,
        C: View + 'static,
    {
        let popup_factory: OverlayViewFactory =
            Arc::new(move || Box::new(popup_content()) as Box<dyn AnyView>);
        Self {
            anchor,
            popup_factory,
            placement: Placement::BottomStart,
            popup_width: PopupWidth::Window,
            is_shown,
            visibility_binding: None,
            dismiss_on_outside_click: true,
            dismiss_on_escape: true,
            on_dismiss: None,
            on_pop_attempt: None,
            attaches_focus: None,
            callout: None,
        }
    }

    /// Create a popup whose visibility tracks an exact binding edge owned by
    /// the popup element. Binding replacement is gap-free on rebuild and
    /// unmount drops only this one lease.
    pub fn from_binding<F, C>(anchor: V, is_shown: Binding<bool>, popup_content: F) -> Self
    where
        F: Fn() -> C + Send + Sync + 'static,
        C: View + 'static,
    {
        let mut popup = Self::new(anchor, false, popup_content);
        popup.visibility_binding = Some(is_shown);
        popup
    }

    /// Set the popup placement.
    #[must_use]
    pub fn placement(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self
    }

    /// Set how the popup is bounded horizontally during measurement.
    /// Affects what `.fill_width()` resolves to inside the popup content.
    /// Defaults to `PopupWidth::Window`.
    ///
    /// Use `PopupWidth::AnchorWidth` for dropdowns and similar controls
    /// that should match their trigger; use `PopupWidth::Fixed(_)` for a
    /// fixed cap.
    #[must_use]
    pub fn popup_width(mut self, width: PopupWidth) -> Self {
        self.popup_width = width;
        self
    }

    /// Attach opt-in callout (beak/notch) styling. The layer draws fill +
    /// border + shadow + beak aimed at the anchor. Defaults to no callout.
    #[must_use]
    pub fn callout(mut self, callout: CalloutStyle) -> Self {
        self.callout = Some(callout);
        self
    }

    /// Set whether clicks outside the popup dismiss it.
    #[must_use]
    pub fn dismiss_on_outside_click(mut self, dismiss: bool) -> Self {
        self.dismiss_on_outside_click = dismiss;
        self
    }

    /// Set whether pressing `Esc` dismisses the popup.
    #[must_use]
    pub fn dismiss_on_escape(mut self, dismiss_on_escape: bool) -> Self {
        self.dismiss_on_escape = dismiss_on_escape;
        self
    }

    /// Set a callback to run when this popup is dismissed.
    #[must_use]
    pub fn on_dismiss<F>(mut self, on_dismiss: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_dismiss = Some(Arc::new(on_dismiss));
        self
    }

    /// Intercept pop attempts. Return
    /// [`PopDecision::Veto`](crate::overlay::PopDecision) to keep the
    /// popup mounted (e.g. for an unsaved-changes prompt); return
    /// [`PopDecision::Allow`](crate::overlay::PopDecision) to let the
    /// dismiss proceed. Without this callback every pop request is
    /// allowed.
    #[must_use]
    pub fn on_pop_attempt<F>(mut self, on_pop_attempt: F) -> Self
    where
        F: Fn() -> crate::overlay::PopDecision + Send + Sync + 'static,
    {
        self.on_pop_attempt = Some(Arc::new(on_pop_attempt));
        self
    }

    /// Attach this popup to a focused element via its [`FocusState`].
    /// Presses inside the popup count as "inside" for the focused
    /// element's
    /// [`blur_on_outside_press`](crate::state::FocusState::blur_on_outside_press)
    /// observer, so clicking on dropdown content does not blur the
    /// owning field. Pair with `focused.blur_on_outside_press()` at
    /// the field call site.
    ///
    /// The focus state's bound element id is resolved at request-
    /// collection time, after the field has registered itself in its
    /// `build` pass — no manual id threading is required.
    #[must_use]
    pub fn attaches_focus(mut self, focus_state: crate::state::FocusState) -> Self {
        self.attaches_focus = Some(focus_state);
        self
    }
}

/// Element for a popup wrapper.
pub struct PopupElement {
    /// Stable element id.
    id: ElementId,
    /// Anchor subtree.
    child: ElementNode,
    /// Cached anchor bounds in local coordinates.
    child_bounds: Rect,
    /// Anchor bounds in window coordinates for overlay placement.
    anchor_bounds: Rect,
    /// Stable declarative request key for this popup instance.
    request_key: OverlayRequestKey,
    /// Content generation stamped onto emitted requests (audit C-019).
    /// Bumped on every provider rebuild; see [`TooltipElement`].
    content_generation: u64,
    /// Factory that builds popup content views on demand.
    popup_factory: OverlayViewFactory,
    /// Where to position the popup.
    placement: Placement,
    /// How the popup is bounded horizontally during measurement.
    popup_width: PopupWidth,
    /// Whether the popup is shown.
    is_shown: bool,
    visibility_dependency: Option<DirectDependency>,
    /// Whether clicking outside the popup dismisses it.
    dismiss_on_outside_click: bool,
    /// Whether `Esc` dismisses the popup.
    dismiss_on_escape: bool,
    /// Optional callback invoked when the popup is dismissed.
    on_dismiss: Option<OverlayDismissCallback>,
    /// Optional pop-intercept callback.
    on_pop_attempt: Option<super::types::OverlayPopAttemptCallback>,
    /// Optional focused-element binding this popup attaches to as a
    /// focus region. The contained `FocusState` carries the element
    /// id of the focusable that owns it, resolved at request-
    /// collection time and emitted through
    /// `OverlayRoute::focus_region_of`.
    attaches_focus: Option<crate::state::FocusState>,
    /// Opt-in callout (beak/notch) styling. `None` ⇒ plain anchored overlay.
    callout: Option<CalloutStyle>,
    retained: RetainedRemovals,
}

impl<V: View> View for Popup<V> {
    type Element = PopupElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let (is_shown, visibility_dependency) =
            self.visibility_binding
                .as_ref()
                .map_or((self.is_shown, None), |binding| {
                    let target = SubscriberTarget::for_element(
                        id,
                        ctx,
                        crate::component::DirtyKind::Rebuild,
                    );
                    let (snapshot, dependency) = DirectDependency::subscribe(binding, target);
                    (snapshot.unwrap_or(false), Some(dependency))
                });
        PopupElement {
            id,
            child: self.anchor.build_any(ctx),
            child_bounds: Rect::ZERO,
            anchor_bounds: Rect::ZERO,
            request_key: OverlayRequestKey::new(),
            content_generation: 0,
            popup_factory: self.popup_factory.clone(),
            placement: self.placement,
            popup_width: self.popup_width,
            is_shown,
            visibility_dependency,
            dismiss_on_outside_click: self.dismiss_on_outside_click,
            dismiss_on_escape: self.dismiss_on_escape,
            on_dismiss: self.on_dismiss.clone(),
            on_pop_attempt: self.on_pop_attempt.clone(),
            attaches_focus: self.attaches_focus.clone(),
            callout: self.callout,
            retained: RetainedRemovals::default(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): popup config is
    /// content-level (the popup content lives in the overlay tree); the
    /// anchor child's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let target =
            SubscriberTarget::for_element(element.id, ctx, crate::component::DirtyKind::Rebuild);
        let (visibility_snapshot, dependency_update) = DirectDependency::prepare_optional_read(
            element.visibility_dependency.as_ref(),
            self.visibility_binding.as_ref(),
            target,
        );
        let is_shown = if self.visibility_binding.is_some() {
            visibility_snapshot.flatten().unwrap_or(false)
        } else {
            self.is_shown
        };
        let (anchor_outcome, anchor_matched) =
            Reconciler::reconcile_any_with_outcome(&self.anchor, element.child.as_mut(), ctx);
        let anchor_outcome = if anchor_matched {
            anchor_outcome
        } else {
            let old = std::mem::replace(&mut element.child, self.anchor.build_any(ctx));
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };

        let visibility_changed = element.is_shown != is_shown;
        let placement_changed = element.placement != self.placement;
        let popup_width_changed = element.popup_width != self.popup_width;
        let outside_changed = element.dismiss_on_outside_click != self.dismiss_on_outside_click;
        let escape_changed = element.dismiss_on_escape != self.dismiss_on_escape;
        let callback_changed = match (&element.on_dismiss, &self.on_dismiss) {
            (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
            (None, None) => false,
            _ => true,
        };
        let attaches_focus_changed = match (&element.attaches_focus, &self.attaches_focus) {
            (Some(old), Some(new)) => !old.shares_state(new),
            (None, None) => false,
            _ => true,
        };
        let pop_attempt_changed = match (&element.on_pop_attempt, &self.on_pop_attempt) {
            (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
            (None, None) => false,
            _ => true,
        };
        let callout_changed = element.callout != self.callout;
        // Audit C-019: the replaced factory may capture fresh state, so
        // re-emitted requests must cross the sync's generation gate.
        element.content_generation = element.content_generation.wrapping_add(1);
        element.popup_factory = self.popup_factory.clone();
        element.placement = self.placement;
        element.popup_width = self.popup_width;
        element.is_shown = is_shown;
        element.dismiss_on_outside_click = self.dismiss_on_outside_click;
        element.dismiss_on_escape = self.dismiss_on_escape;
        element.on_dismiss = self.on_dismiss.clone();
        element.on_pop_attempt = self.on_pop_attempt.clone();
        element.attaches_focus = self.attaches_focus.clone();
        element.callout = self.callout;

        let own = if visibility_changed
            || placement_changed
            || popup_width_changed
            || outside_changed
            || escape_changed
            || callback_changed
            || attaches_focus_changed
            || pop_attempt_changed
            || callout_changed
        {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        let outcome = own.merge(anchor_outcome);
        dependency_update.commit(&mut element.visibility_dependency);
        outcome
    }
}

impl Element for PopupElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: forward our constraints to the anchor child,
        // adopt its size, and record the child's full-bleed LOCAL bounds.
        //
        // Single-pass layout records the anchor's LOCAL rect. The request also
        // carries this provider's ElementId; the container's post-layout
        // overlay refresh resolves that id through the current tree and
        // translates the local rect to its absolute window position.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        let own = constraints.constrain(size);
        self.child_bounds = Rect::new(Point::ZERO, own);
        self.anchor_bounds = self.child_bounds;
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_overlay_provider(&self) -> Option<&dyn OverlayProvider> {
        Some(self)
    }

    fn as_overlay_provider_mut(&mut self) -> Option<&mut dyn OverlayProvider> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl OverlayProvider for PopupElement {
    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>) {
        if !self.is_shown {
            return;
        }
        // Express the popup's outside-click toggle through the typed route
        // policy so it reaches the layer as typed data.
        let barrier = if self.dismiss_on_outside_click {
            BarrierBehavior::DismissOnOutsidePress
        } else {
            BarrierBehavior::None
        };
        let mut route = OverlayRoute::popup(
            self.anchor_bounds,
            self.placement,
            self.popup_factory.clone(),
        )
        .popup_width(self.popup_width)
        .barrier(barrier)
        .focus_scope(FocusScopeBehavior::Inherit)
        .dismiss_on_escape(self.dismiss_on_escape)
        .with_request_key(self.request_key);
        if let Some(callback) = self.on_dismiss.clone() {
            route = route.on_pop(move || callback());
        }
        if let Some(callback) = self.on_pop_attempt.clone() {
            route = route.on_pop_attempt(move || callback());
        }
        if let Some(state) = self.attaches_focus.as_ref()
            && let Some(focused_id) = state.bound_element_id()
        {
            route = route.focus_region_of(focused_id);
        }
        if let Some(callout) = self.callout {
            route = route.callout(callout);
        }
        let mut request = route.into_request();
        // Resolve the absolute anchor post-layout. `layout` only captured
        // the anchor child's LOCAL rect into `anchor_bounds`;
        // `refresh_declarative_anchor_overlays` rewrites the popup anchor
        // origin to this element's absolute window bounds, keeping the
        // locally-measured size.
        request.anchor_element = Some(self.id);
        request.content_generation = self.content_generation;
        requests.push(request);
    }
}

impl PopupElement {
    /// Get the popup placement.
    #[inline]
    pub fn placement(&self) -> Placement {
        self.placement
    }

    /// Check if the popup is shown.
    #[inline]
    pub fn is_shown(&self) -> bool {
        self.is_shown
    }

    /// Return whether outside clicks dismiss this popup.
    #[inline]
    pub fn dismisses_on_outside_click(&self) -> bool {
        self.dismiss_on_outside_click
    }

    /// Return whether `Esc` dismisses this popup.
    #[inline]
    pub fn dismisses_on_escape(&self) -> bool {
        self.dismiss_on_escape
    }

    /// Get the anchor bounds used to place the popup overlay.
    #[inline]
    pub fn anchor_bounds(&self) -> Rect {
        self.anchor_bounds
    }
}

/// A view wrapper that declaratively shows modal content.
///
/// Modal content is rendered in the unified overlay layer, not inside this
/// element's normal layout subtree.
pub struct Modal<V> {
    /// The wrapped app content.
    content: V,
    /// Factory that builds modal content views on demand.
    modal_factory: OverlayViewFactory,
    /// Whether the modal should currently be shown.
    is_shown: bool,
    /// Optional retained source for binding-driven visibility.
    visibility_binding: Option<Binding<bool>>,
    /// Whether to render a backdrop behind modal content.
    backdrop: bool,
    /// Scrim (backdrop dim) color painted behind the modal.
    scrim: Color,
    /// Whether a backdrop click should dismiss the modal.
    dismiss_on_backdrop: bool,
    /// Whether `Esc` should dismiss the modal.
    dismiss_on_escape: bool,
    /// Optional callback invoked when modal is dismissed.
    on_dismiss: Option<OverlayDismissCallback>,
}

impl<V> Modal<V> {
    /// Create a new modal wrapper.
    pub fn new<F, M>(content: V, is_shown: bool, modal_content: F) -> Self
    where
        F: Fn() -> M + Send + Sync + 'static,
        M: View + 'static,
    {
        let modal_factory: OverlayViewFactory =
            Arc::new(move || Box::new(modal_content()) as Box<dyn AnyView>);
        Self {
            content,
            modal_factory,
            is_shown,
            visibility_binding: None,
            backdrop: true,
            scrim: Color::rgba(0, 0, 0, 102),
            dismiss_on_backdrop: true,
            dismiss_on_escape: true,
            on_dismiss: None,
        }
    }

    /// Create a modal whose visibility tracks an exact binding edge owned by
    /// the modal element.
    pub fn from_binding<F, M>(content: V, is_shown: Binding<bool>, modal_content: F) -> Self
    where
        F: Fn() -> M + Send + Sync + 'static,
        M: View + 'static,
    {
        let mut modal = Self::new(content, false, modal_content);
        modal.visibility_binding = Some(is_shown);
        modal
    }

    /// Set whether to draw a dimmed backdrop behind the modal.
    #[must_use]
    pub fn backdrop(mut self, backdrop: bool) -> Self {
        self.backdrop = backdrop;
        self
    }

    /// Set the scrim (backdrop dim) color painted behind the modal.
    ///
    /// Defaults to `Color::rgba(0, 0, 0, 102)` (~40% black). Has no
    /// effect when [`backdrop`](Self::backdrop) is `false`.
    #[must_use]
    pub fn scrim(mut self, color: Color) -> Self {
        self.scrim = color;
        self
    }

    /// Set whether backdrop clicks dismiss this modal.
    #[must_use]
    pub fn dismiss_on_backdrop(mut self, dismiss_on_backdrop: bool) -> Self {
        self.dismiss_on_backdrop = dismiss_on_backdrop;
        self
    }

    /// Set whether pressing `Esc` dismisses this modal. Defaults to
    /// `true` to match HTML `<dialog closedby="any">` and SwiftUI sheet
    /// semantics. Disable for modals whose content owns the Esc key
    /// (e.g. an IME compose dialog).
    #[must_use]
    pub fn dismiss_on_escape(mut self, dismiss_on_escape: bool) -> Self {
        self.dismiss_on_escape = dismiss_on_escape;
        self
    }

    /// Set a callback to run when this modal is dismissed.
    #[must_use]
    pub fn on_dismiss<F>(mut self, on_dismiss: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_dismiss = Some(Arc::new(on_dismiss));
        self
    }
}

/// Element backing [`Modal`].
pub struct ModalElement {
    /// Stable element id.
    id: ElementId,
    /// Wrapped app content subtree.
    children: Vec<ElementNode>,
    /// Cached child bounds in local coordinates.
    child_bounds: Vec<Rect>,
    /// Stable declarative request key for this modal instance.
    request_key: OverlayRequestKey,
    /// Content generation stamped onto emitted requests (audit C-019).
    /// Bumped on every provider rebuild; see [`TooltipElement`].
    content_generation: u64,
    /// Factory that builds modal content views on demand.
    modal_factory: OverlayViewFactory,
    /// Whether the modal should currently be shown.
    is_shown: bool,
    visibility_dependency: Option<DirectDependency>,
    /// Whether to draw a backdrop behind modal content.
    backdrop: bool,
    /// Scrim (backdrop dim) color painted behind the modal.
    scrim: Color,
    /// Whether backdrop clicks should dismiss this modal.
    dismiss_on_backdrop: bool,
    /// Whether `Esc` should dismiss this modal.
    dismiss_on_escape: bool,
    /// Optional callback invoked when modal is dismissed.
    on_dismiss: Option<OverlayDismissCallback>,
    retained: RetainedRemovals,
}

impl<V: View> View for Modal<V> {
    type Element = ModalElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let (is_shown, visibility_dependency) =
            self.visibility_binding
                .as_ref()
                .map_or((self.is_shown, None), |binding| {
                    let target = SubscriberTarget::for_element(
                        id,
                        ctx,
                        crate::component::DirtyKind::Rebuild,
                    );
                    let (snapshot, dependency) = DirectDependency::subscribe(binding, target);
                    (snapshot.unwrap_or(false), Some(dependency))
                });
        ModalElement {
            id,
            children: vec![self.content.build_any(ctx)],
            child_bounds: vec![Rect::ZERO],
            request_key: OverlayRequestKey::new(),
            content_generation: 0,
            modal_factory: self.modal_factory.clone(),
            is_shown,
            visibility_dependency,
            backdrop: self.backdrop,
            scrim: self.scrim,
            dismiss_on_backdrop: self.dismiss_on_backdrop,
            dismiss_on_escape: self.dismiss_on_escape,
            on_dismiss: self.on_dismiss.clone(),
            retained: RetainedRemovals::default(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): modal config is
    /// content-level (modal content lives in the overlay tree); the app
    /// content child's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let target =
            SubscriberTarget::for_element(element.id, ctx, crate::component::DirtyKind::Rebuild);
        let (visibility_snapshot, dependency_update) = DirectDependency::prepare_optional_read(
            element.visibility_dependency.as_ref(),
            self.visibility_binding.as_ref(),
            target,
        );
        let is_shown = if self.visibility_binding.is_some() {
            visibility_snapshot.flatten().unwrap_or(false)
        } else {
            self.is_shown
        };
        // Audit C-019: the replaced factory may capture fresh state, so
        // re-emitted requests must cross the sync's generation gate.
        element.content_generation = element.content_generation.wrapping_add(1);
        element.modal_factory = self.modal_factory.clone();
        let visibility_changed = element.is_shown != is_shown;
        let backdrop_changed = element.backdrop != self.backdrop;
        let scrim_changed = element.scrim != self.scrim;
        let dismiss_changed = element.dismiss_on_backdrop != self.dismiss_on_backdrop;
        let escape_changed = element.dismiss_on_escape != self.dismiss_on_escape;
        let callback_changed = match (&element.on_dismiss, &self.on_dismiss) {
            (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
            (None, None) => false,
            _ => true,
        };
        element.is_shown = is_shown;
        element.backdrop = self.backdrop;
        element.scrim = self.scrim;
        element.dismiss_on_backdrop = self.dismiss_on_backdrop;
        element.dismiss_on_escape = self.dismiss_on_escape;
        element.on_dismiss = self.on_dismiss.clone();

        let (child_outcome, child_matched) = Reconciler::reconcile_any_with_outcome(
            &self.content,
            element.children[0].as_mut(),
            ctx,
        );
        let child_outcome = if child_matched {
            child_outcome
        } else {
            let old = std::mem::replace(&mut element.children[0], self.content.build_any(ctx));
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[0],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };
        let own = if visibility_changed
            || backdrop_changed
            || scrim_changed
            || dismiss_changed
            || escape_changed
            || callback_changed
        {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        let outcome = own.merge(child_outcome);
        dependency_update.commit(&mut element.visibility_dependency);
        outcome
    }
}

impl Element for ModalElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper around the app content: forward our constraints to
        // the single child, adopt its size, and record its full-bleed LOCAL
        // bounds. Modal content itself is rendered by the unified overlay
        // layer, not here.
        let size = ctx.layout_child(&mut self.children[0], constraints, true);
        let own = constraints.constrain(size);
        self.child_bounds[0] = Rect::new(Point::ZERO, own);
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.children[0].render(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_overlay_provider(&self) -> Option<&dyn OverlayProvider> {
        Some(self)
    }

    fn as_overlay_provider_mut(&mut self) -> Option<&mut dyn OverlayProvider> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl OverlayProvider for ModalElement {
    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>) {
        if !self.is_shown {
            return;
        }
        let barrier = BarrierBehavior::Modal {
            backdrop: if self.backdrop {
                Some(self.scrim)
            } else {
                None
            },
        };
        let mut route = OverlayRoute::modal(self.modal_factory.clone())
            .barrier(barrier)
            .focus_scope(FocusScopeBehavior::Isolated)
            .dismiss_on_outside_press(self.dismiss_on_backdrop)
            .dismiss_on_escape(self.dismiss_on_escape)
            .with_request_key(self.request_key);
        if let Some(callback) = self.on_dismiss.clone() {
            route = route.on_pop(move || callback());
        }
        let mut request = route.into_request();
        request.content_generation = self.content_generation;
        requests.push(request);
    }
}

impl ModalElement {
    /// Return whether this modal is currently shown.
    #[inline]
    pub fn is_shown(&self) -> bool {
        self.is_shown
    }
}

impl Lifecycle for TooltipElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        self.scheduler = Some(Arc::clone(ctx.scheduler()));
        self.overlay_registry = ctx.overlay_providers().cloned();
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        // Drop any pending hover-dwell registration, which cancels it. Reset
        // `hovered` with the rest of the dwell state: it mirrors the hover
        // trackers and an unmounted element can no longer be a tracker's
        // target — a latched `true` would make `set_hovered(true)`'s
        // equal-value early-return swallow the next genuine enter after any
        // future remount, leaving the dwell permanently unregistrable.
        self.hovered = false;
        self.delay_task = None;
        self.delay_elapsed.store(false, Ordering::Relaxed);
        self.retained.unmount_all();
        self.scheduler = None;
        self.overlay_registry = None;
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl Lifecycle for PopupElement {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        if let Some(dependency) = &mut self.visibility_dependency {
            dependency.detach();
        }
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl Lifecycle for ModalElement {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        if let Some(dependency) = &mut self.visibility_dependency {
            dependency.detach();
        }
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for TooltipElement {
    fn on_event(
        &mut self,
        event: &crate::component::InputEvent,
        ctx: &crate::component::EventContext,
        bounds: Rect,
    ) -> crate::component::EventOutcome {
        use crate::component::InputEvent;

        // Show/hide is owned by the GENUINE hover target only. The centralized
        // hover tracker synthesizes `PointerEntered` / `MouseLeft` and
        // dispatches them to the one element it resolved (target id == that
        // element). But a layout container (`Stack`) re-broadcasts every
        // non-positional event to ALL its children with the *same* `ctx` (see
        // `stack.rs::on_event`, the `_ => true` arm). So when the hover target
        // resolves to a grid container, every descendant cell's tooltip
        // receives the enter/leave as collateral — each carrying the
        // container's `target_id`, not its own. Acting on those broadcasts
        // opened every cell's card at once and flickered the real one off via
        // the broadcast `MouseLeft` (client-app date-picker grid: the card
        // appeared to "not display" because the genuine show was immediately
        // hidden by the next broadcast leave). Gate on target identity so only
        // the element the tracker actually targeted reacts.
        let is_genuine_target = ctx.target_id == self.id;

        let hover_result = match event {
            InputEvent::PointerEntered { x, y, .. } if is_genuine_target => {
                let pos = Point::new(*x, *y);
                // For follow-cursor, additionally require the pointer to be
                // inside the anchor. Even a genuine-target enter can carry an
                // off-anchor position when the active-hit result's id and path
                // diverge across a rebuild (observed: a weekend cell's card
                // opened ~140 px from the cursor). Never open the card
                // off-anchor; dismiss if one is somehow already open.
                if self.follow_cursor && !bounds.contains(pos) {
                    self.set_hovered(false)
                } else {
                    if self.follow_cursor {
                        self.pointer = pos;
                    }
                    self.set_hovered(true)
                }
            }
            InputEvent::MouseLeft { .. } if is_genuine_target => self.set_hovered(false),
            _ => crate::component::EventOutcome::ignored(),
        };

        let child_bounds = self.absolute_child_bounds(bounds);
        hover_result.or(self.child.on_event(event, ctx, child_bounds))
    }

    fn on_passive_hover_move(&mut self, position: Point, _bounds: Rect) -> EventInvalidation {
        self.on_pointer_move(position.x, position.y)
    }
}

impl EventHandler for PopupElement {
    fn on_event(
        &mut self,
        event: &crate::component::InputEvent,
        ctx: &crate::component::EventContext,
        bounds: Rect,
    ) -> crate::component::EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl EventHandler for ModalElement {
    fn on_event(
        &mut self,
        event: &crate::component::InputEvent,
        ctx: &crate::component::EventContext,
        bounds: Rect,
    ) -> crate::component::EventOutcome {
        self.children[0].on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests;
