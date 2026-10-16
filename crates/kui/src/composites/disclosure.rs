//! Expand/collapse disclosure composite.
//!
//! A focusable header that toggles a collapsible body. Controlled via a
//! `Binding<bool>` (like [`Checkbox`](super::Checkbox)). The body is present
//! in the element tree only while expanded — collapsed, it is not rendered,
//! hit-tested, focusable, or in the accessibility tree. The caret rotates with
//! a reduced-motion-aware animation; the body shows/hides instantly.

use std::sync::Arc;
use std::time::Duration;

use crate::accessibility::{
    AccessibilityAction, AccessibilityNode, AccessibilityRole, AccessibilityState,
};
use crate::animation::{
    AnimationChannel, AnimationController, AnimationPolicy, AnimationSpec, Curve, ListenerHandle,
    ResolvedAnimationSpec,
};
use crate::component::interactive::InteractionBindings;
use crate::component::{
    Accessible, AnyView, BuildContext, DirtyFlags, Element, ElementNode, EventContext,
    EventHandler, EventOutcome, Focusable, InputEvent, LayoutCtx, Lifecycle, RebuildOutcome, View,
};
use crate::gesture::Gesture;
use crate::input::{CursorStyle, Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{ElementId, FocusBehavior};
use crate::layout::{BoxConstraints, Flexibility, Point, Rect, Size, Transform2D};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::state::Binding;
use crate::style::{Color, LineCap, LineJoin, Stroke};

/// Where the caret sits relative to the header content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Indicator {
    /// Caret on the trailing edge (default; matches the Settings nav design).
    #[default]
    Trailing,
    /// Caret on the leading edge (conventional disclosure triangle).
    Leading,
    /// No caret drawn (and no slot reserved).
    None,
}

/// Visual styling for a [`Disclosure`].
#[derive(Debug, Clone, PartialEq)]
pub struct DisclosureStyle {
    /// Caret stroke color.
    pub caret_color: Color,
    /// Caret half-size (px). The chevron is flat (~2:1): it spans ~2·caret_size
    /// along its wide axis and ~caret_size across.
    pub caret_size: f32,
    /// Caret stroke width (px).
    pub caret_width: f32,
    /// Gap between caret slot and header content (px).
    pub caret_gap: f32,
    /// Complete caret-rotation animation, resolved on the motion channel.
    pub caret_animation: AnimationSpec,
    /// Background color drawn behind the header row when the pointer hovers it.
    ///
    /// Defaults to fully transparent (`Color::TRANSPARENT`) so existing
    /// disclosures are unaffected; set to a semi-transparent or opaque color
    /// to show a hover highlight.
    pub header_background_hovered: Color,
    /// Corner radius of the hover-background rounded rect (px).
    ///
    /// Defaults to `6.0`.
    pub header_corner_radius: f32,
}

impl Default for DisclosureStyle {
    fn default() -> Self {
        Self {
            caret_color: Color::rgba(0x8a, 0x8a, 0x8a, 0xff),
            caret_size: 4.0,
            caret_width: 1.5,
            caret_gap: 6.0,
            caret_animation: AnimationSpec::tween(Duration::from_millis(140), Curve::EaseOut),
            header_background_hovered: Color::TRANSPARENT,
            header_corner_radius: 6.0,
        }
    }
}

type ToggleFn = Arc<dyn Fn(bool) + Send + Sync>;

/// A controlled expand/collapse disclosure.
///
/// # Example
///
/// ```ignore
/// use kui::component::primitives::TextView;
/// use kui::composites::{Disclosure, Indicator};
///
/// Disclosure::new(expanded, TextView::new("Market Data"), body_view)
///     .name("Market Data")
///     .indicator(Indicator::Leading)
///     .on_toggle(|now| tracing::debug!(expanded = now, "disclosure toggled"))
/// ```
pub struct Disclosure<H, B> {
    expanded: Binding<bool>,
    header: H,
    body: B,
    style: DisclosureStyle,
    indicator: Indicator,
    disabled: bool,
    name: Option<String>,
    on_toggle: Option<ToggleFn>,
}

impl<H: View, B: View> Disclosure<H, B> {
    /// Create a disclosure whose expansion is driven by `expanded`.
    pub fn new(expanded: Binding<bool>, header: H, body: B) -> Self {
        Self {
            expanded,
            header,
            body,
            style: DisclosureStyle::default(),
            indicator: Indicator::default(),
            disabled: false,
            name: None,
            on_toggle: None,
        }
    }

    /// Override the visual style.
    #[must_use]
    pub fn style(mut self, style: DisclosureStyle) -> Self {
        self.style = style;
        self
    }

    /// Set the caret position (or `Indicator::None`).
    #[must_use]
    pub fn indicator(mut self, indicator: Indicator) -> Self {
        self.indicator = indicator;
        self
    }

    /// Disable interaction.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Set the accessible name for the header (defaults to none).
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Run a callback after each toggle, with the new expanded value.
    #[must_use]
    pub fn on_toggle(mut self, f: impl Fn(bool) + Send + Sync + 'static) -> Self {
        self.on_toggle = Some(Arc::new(f));
        self
    }
}

/// Element backing [`Disclosure`].
pub struct DisclosureElement {
    id: ElementId,
    expanded: Binding<bool>,
    expanded_dependency: DirectDependency,
    disabled: bool,
    style: DisclosureStyle,
    indicator: Indicator,
    name: Option<String>,
    on_toggle: Option<ToggleFn>,
    // Read by the interaction (focus) and accessibility tasks; stored now so
    // `build`/`rebuild` wire the interaction bindings up front.
    focused: Binding<bool>,
    /// Hover state for the header row. Set by `PointerEntered`/`MouseMoved`
    /// (scoped to the header via `tap_in_header`) and cleared by `MouseLeft`.
    hovered: Binding<bool>,
    /// `[header]` when collapsed, `[header, body]` when expanded.
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    /// Caret rotation fraction 0.0 (collapsed) .. 1.0 (expanded).
    ///
    /// Fallback value read by [`Self::render_caret`] only when there is no
    /// live [`Self::caret`] controller (i.e. unmounted unit tests). Once
    /// mounted, the rendered fraction is read directly off the controller so
    /// the chevron interpolates each frame as the animation advances.
    caret_fraction: f32,
    /// Drives the caret rotation fraction in `[0, 1]`. Constructed in
    /// [`Self::on_mount`] once the scheduler is available; `None` pre-mount.
    caret: Option<AnimationController>,
    /// Listener handle from [`MountContext::observe`] on `Lane::Paint`; marks
    /// this element each tick so it repaints while the caret rotates.
    /// Dropping it unsubscribes.
    caret_sub: Option<ListenerHandle>,
    /// Snapshot of the environment animation policy, taken in build/rebuild.
    policy: AnimationPolicy,
    resolved_caret_animation: Option<ResolvedAnimationSpec>,
    dirty: DirtyFlags,
}

impl<H: View, B: View> View for Disclosure<H, B> {
    type Element = DisclosureElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let InteractionBindings {
            focused: Some(focused),
            hovered: Some(hovered),
            ..
        } = InteractionBindings::builder(ctx, id)
            .focused()
            .hovered()
            .build()
        else {
            unreachable!("requested slots are always populated by the builder")
        };

        let target = SubscriberTarget::for_element(id, ctx, crate::component::DirtyKind::Rebuild)
            .with_accessibility();
        let (expanded, expanded_dependency) = DirectDependency::subscribe(&self.expanded, target);
        let expanded = expanded.unwrap_or(false);
        let mut children = vec![self.header.build_any(ctx)];
        let mut child_bounds = vec![Rect::ZERO];
        if expanded {
            children.push(self.body.build_any(ctx));
            child_bounds.push(Rect::ZERO);
        }

        let policy = ctx.animation_policy();
        DisclosureElement {
            id,
            expanded: self.expanded.clone(),
            expanded_dependency,
            disabled: self.disabled,
            style: self.style.clone(),
            indicator: self.indicator,
            name: self.name.clone(),
            on_toggle: self.on_toggle.clone(),
            focused,
            hovered,
            children,
            child_bounds,
            caret_fraction: if expanded { 1.0 } else { 0.0 },
            caret: None,
            caret_sub: None,
            resolved_caret_animation: self
                .style
                .caret_animation
                .resolve(policy, AnimationChannel::Motion),
            policy,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// The disclosure's own fields are content; the body appearing or
    /// disappearing is structural. The header and a body that stays are
    /// reconciled, so their outcomes merge into the disclosure's and a write
    /// below either leaves the disclosure clean.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let header = reconcile_child(&self.header, &mut element.children[0], ctx);

        // Capture the prior expansion state BEFORE `sync_body` mutates children
        // so we can detect external `set()` flips and retarget the caret.
        let was_expanded = element.children.len() > 1;
        let target =
            SubscriberTarget::for_element(element.id, ctx, crate::component::DirtyKind::Rebuild)
                .with_accessibility();
        let (expanded, dependency_update) = element
            .expanded_dependency
            .prepare_read_or_replace(&self.expanded, target);
        let expanded = expanded.unwrap_or(false);

        let style_changed = element.style != self.style;
        let name_changed = element.name != self.name;
        let own_changed = element.disabled != self.disabled
            || style_changed
            || element.indicator != self.indicator
            || name_changed;
        element.expanded = self.expanded.clone();
        element.disabled = self.disabled;
        if style_changed {
            element.style.clone_from(&self.style);
        }
        element.indicator = self.indicator;
        if name_changed {
            element.name.clone_from(&self.name);
        }
        element.on_toggle = self.on_toggle.clone();
        // Snapshot policy before `animate_caret` so the retarget honors it.
        element.policy = ctx.animation_policy();
        let resolved_caret_animation = element
            .style
            .caret_animation
            .resolve(element.policy, AnimationChannel::Motion);
        if was_expanded == expanded
            && element.apply_caret_animation_change(resolved_caret_animation)
        {
            element.dirty.mark_paint();
        }

        let body = element.sync_body(&self.body, expanded, ctx);
        if was_expanded != expanded {
            // External `set(...)` flipped the binding; the toggle path never
            // ran, so retarget the caret here (tweens when mounted, snaps when
            // unmounted — `animate_caret` reads the target from the binding).
            element.animate_caret(element.policy);
        }
        element.dirty.clear_rebuild();
        dependency_update.commit(&mut element.expanded_dependency);
        let own = if own_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(header).merge(body)
    }
}

/// Reconcile one child slot with its view. A child of another element type is
/// unmounted and replaced, which is structural.
fn reconcile_child(
    view: &dyn AnyView,
    slot: &mut ElementNode,
    ctx: &mut BuildContext,
) -> RebuildOutcome {
    let (outcome, matched) = Reconciler::reconcile_any_with_outcome(view, slot.as_mut(), ctx);
    if matched {
        return outcome;
    }
    let mut old = std::mem::replace(slot, Reconciler::build_settled(view, ctx));
    ctx.unmount_tree(old.as_mut());
    RebuildOutcome::StructureChanged
}

impl DisclosureElement {
    /// Reconcile body presence against `want`: structural when the body
    /// appears or disappears, the body's own outcome while it stays.
    fn sync_body<B: View>(
        &mut self,
        body: &B,
        want: bool,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let have = self.children.len() > 1;
        match (have, want) {
            (false, true) => {
                self.children.push(Reconciler::build_settled(body, ctx));
                self.child_bounds.push(Rect::ZERO);
                RebuildOutcome::StructureChanged
            }
            (true, false) => {
                let mut removed = self.children.pop().expect("expanded body exists");
                ctx.unmount_tree(removed.as_mut());
                self.child_bounds.pop();
                RebuildOutcome::StructureChanged
            }
            (true, true) => reconcile_child(body, &mut self.children[1], ctx),
            (false, false) => RebuildOutcome::NoChange,
        }
    }

    /// Width reserved for the caret slot (0 when `Indicator::None`).
    fn caret_slot(&self) -> f32 {
        match self.indicator {
            Indicator::None => 0.0,
            _ => self.style.caret_size * 2.0 + self.style.caret_gap,
        }
    }

    /// Kick the caret rotation toward the current expanded state after
    /// resolving the complete authored spec on the motion channel.
    fn animate_caret(&mut self, policy: AnimationPolicy) {
        let target = if self.expanded.try_get().unwrap_or(false) {
            1.0
        } else {
            0.0
        };
        let animation = self
            .style
            .caret_animation
            .resolve(policy, AnimationChannel::Motion);
        self.resolved_caret_animation = animation.clone();
        match (&self.caret, animation) {
            (Some(controller), Some(animation)) => {
                // Production path: genuinely interpolate. The Paint-lane
                // `observe` subscription installed in `on_mount` repaints
                // each tick, and `render_caret` reads the controller's live
                // value.
                controller.animate_to(target, animation);
            }
            (Some(controller), None) => {
                controller.set_value(target);
                self.caret_fraction = target as f32;
            }
            (None, animation) => {
                // Unmounted (no controller, e.g. unit tests): only the snap
                // path can move the fallback fraction; the non-snap path leaves
                // it at the start value until a real controller drives it.
                if animation.is_none() {
                    self.caret_fraction = target as f32;
                }
            }
        }
    }

    fn apply_caret_animation_change(&mut self, resolved: Option<ResolvedAnimationSpec>) -> bool {
        if self.resolved_caret_animation == resolved {
            return false;
        }
        let active = self
            .caret
            .as_ref()
            .is_some_and(AnimationController::is_animating);
        if active {
            let target = if self.expanded.try_get().unwrap_or(false) {
                1.0
            } else {
                0.0
            };
            if let Some(controller) = &self.caret {
                match resolved.clone() {
                    Some(animation) => {
                        controller.animate_to(target, animation);
                    }
                    None => {
                        controller.set_value(target);
                        self.caret_fraction = target as f32;
                    }
                }
            }
        }
        self.resolved_caret_animation = resolved;
        active
    }

    /// Horizontal center of the caret for a given rendered width.
    /// `None` when no caret is drawn.
    fn caret_center_x(&self, width: f32) -> Option<f32> {
        match self.indicator {
            Indicator::None => None,
            // Leading: centered in the reserved slot at the left edge.
            Indicator::Leading => Some(self.style.caret_size + self.style.caret_gap / 2.0),
            // Trailing: pinned near the right edge, inside the reserved slot.
            Indicator::Trailing => Some(width - self.style.caret_size - self.style.caret_gap),
        }
    }

    fn render_caret(&self, ctx: &mut RenderContext, size: Size) {
        let Some(cx) = self.caret_center_x(size.width) else {
            return;
        };
        let s = &self.style;
        // Live fraction: read the animating controller value each frame, or
        // fall back to the seeded fraction when unmounted.
        let frac = self
            .caret
            .as_ref()
            .map_or(self.caret_fraction, |c| c.value() as f32);
        // 0 → chevron points right (▸); 1 → rotated 90° to point down (▾).
        let angle = frac * std::f32::consts::FRAC_PI_2;

        let header = self.child_bounds.first().copied().unwrap_or(Rect::ZERO);
        let row_h = header.size.height.max(s.caret_size * 2.0);
        let cy = row_h / 2.0;
        let center = Point::new(cx, cy);
        let stroke = Stroke::new(s.caret_color, s.caret_width)
            .with_line_cap(LineCap::Round)
            .with_line_join(LineJoin::Round);

        // Rotate the chevron about its center: translate to origin, rotate,
        // translate back.
        let transform = Transform2D::from_translation(center)
            .then(&Transform2D::rotate(angle))
            .then(&Transform2D::translate(-center.x, -center.y));
        ctx.with_transform(transform, |ctx| {
            // Flat, modern chevron (~2:1 wide:short, à la Lucide/Heroicons): full
            // vertical half-spread, half-depth tip — so the rotated-down caret reads
            // short rather than a tall 90° V.
            let depth = s.caret_size * 0.5; // tip depth → becomes the down-caret's half-height
            let arm = s.caret_size; // arm half-spread → becomes the down-caret's half-width
            let points = [
                Point::new(cx - depth, cy - arm),
                Point::new(cx + depth, cy),
                Point::new(cx - depth, cy + arm),
            ];
            ctx.draw_path(&points, false, Some(stroke));
        });
    }

    /// Whether an absolute-space tap `position` falls within the header region
    /// (the top row), rather than the body.
    ///
    /// Coordinate spaces: `position` and `bounds` are both absolute (window)
    /// space; `child_bounds` are *local* to this element (relative to
    /// `bounds.origin`). The header row spans the element's full width and the
    /// body, when expanded, is stacked directly below it as `child_bounds[1]`.
    /// So "in the header" is "inside the element but above the body's top
    /// edge". When COLLAPSED there is no body (`child_bounds` has only the
    /// header), so any tap inside `bounds` toggles as before.
    fn tap_in_header(&self, position: Point, bounds: Rect) -> bool {
        if !bounds.contains(position) {
            return false;
        }
        // Body present (expanded): exclude its region. `child_bounds[1]` is the
        // body rect in local space — lift it into absolute space to compare.
        if let Some(body_local) = self.child_bounds.get(1) {
            let body_abs = body_local.offset(bounds.origin.x, bounds.origin.y);
            if body_abs.contains(position) {
                return false;
            }
        }
        true
    }

    /// Whether an absolute-space pointer `position` is over the header **row**
    /// (for hover purposes). Unlike [`Self::tap_in_header`], this uses a
    /// Y-axis-only body check: the body region spans the FULL row width, but
    /// `child_bounds[1]` only reflects the body child's intrinsic width (which
    /// may be narrower than the element). Checking `body.contains(position)`
    /// would classify pointer positions to the right of a narrow body child as
    /// "in the header", producing a false hover highlight below the row.
    ///
    /// This mirrors `cursor_style_at`, which uses the same Y-only test and
    /// carries the same comment.
    fn pointer_in_header(&self, position: Point, bounds: Rect) -> bool {
        if !bounds.contains(position) {
            return false;
        }
        // Convert to element-local y (subtract the element's absolute origin).
        let local_y = position.y - bounds.origin.y;
        match self.child_bounds.get(1) {
            Some(body) => local_y < body.origin.y,
            None => true,
        }
    }

    fn toggle(&mut self) -> EventOutcome {
        if self.disabled {
            return EventOutcome::ignored();
        }
        let now = !self.expanded.try_get().unwrap_or(false);
        self.expanded.set(now);
        if let Some(cb) = &self.on_toggle {
            cb(now);
        }
        // Caret follows the new expanded state; policy read at toggle time.
        self.animate_caret(self.policy);
        if let Some(flags) = self.dirty_flags_mut() {
            flags.mark_rebuild();
        }
        EventOutcome::handled()
    }
}

impl Element for DisclosureElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.policy = ctx.animation_policy();
        let resolved_caret_animation = self
            .style
            .caret_animation
            .resolve(self.policy, AnimationChannel::Motion);
        self.apply_caret_animation_change(resolved_caret_animation);
        let slot = self.caret_slot();
        let max_w = constraints.max.width;

        // Header row: caret slot + header child laid out side by side.
        //
        // Trailing/None: give the header the full element width so a consumer's
        // row background covers the entire row. The caret is drawn on top
        // (overlay) at the trailing edge, so no gutter needs to be reserved.
        // Leading: reserve the left gutter so header content clears the caret.
        let header_max_w = if self.indicator == Indicator::Leading {
            (max_w - slot).max(0.0)
        } else {
            max_w
        };
        let header_constraints =
            BoxConstraints::new(Size::ZERO, Size::new(header_max_w, constraints.max.height));
        let header_size = ctx.layout_child(&mut self.children[0], header_constraints, true);
        let row_h = header_size.height.max(self.style.caret_size * 2.0);
        let header_x = if self.indicator == Indicator::Leading {
            slot
        } else {
            0.0
        };
        let header_y = ((row_h - header_size.height) / 2.0).max(0.0);
        self.child_bounds[0] = Rect::new(Point::new(header_x, header_y), header_size);

        let total_w = if max_w.is_finite() {
            max_w
        } else {
            header_size.width + slot
        };
        let mut total_h = row_h;

        // Body (only when present), full width, stacked below.
        if self.children.len() > 1 {
            let body_constraints =
                BoxConstraints::new(Size::ZERO, Size::new(total_w, constraints.max.height));
            let body_size = ctx.layout_child(&mut self.children[1], body_constraints, true);
            self.child_bounds[1] = Rect::new(Point::new(0.0, total_h), body_size);
            total_h += body_size.height;
        }

        self.dirty.needs_layout = false;
        constraints.constrain(Size::new(total_w, total_h))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // Draw the hover-background behind the header child.
        // Guard: skip if the color is fully transparent (default) so we don't
        // emit a no-op primitive every frame.
        if self.hovered.try_get().unwrap_or(false)
            && !self.style.header_background_hovered.is_transparent()
        {
            // `child_bounds[0]` is the header rect in *local* (element-origin)
            // space — the same space we render children in. We use it directly
            // as the hover-rect bounds so it exactly covers the header row.
            let header_bounds = self.child_bounds.first().copied().unwrap_or(Rect::ZERO);
            // The hover rect should span the full element width (not just the
            // header child's intrinsic width) so the highlight covers the whole
            // row. Use a rect at origin covering the full width and the header
            // height.
            let hover_rect = Rect::from_xywh(0.0, 0.0, size.width, header_bounds.size.height);
            ctx.draw_rect(
                hover_rect,
                &crate::render::BoxStyle::new()
                    .fill(self.style.header_background_hovered)
                    .corner_radius(self.style.header_corner_radius),
            );
        }
        // Children at their cached positions (mirrors stack.rs).
        for (child, bounds) in self.children.iter().zip(self.child_bounds.iter()) {
            ctx.push_transform(Transform2D::from_translation(bounds.origin));
            child.render_culled(ctx, bounds.size);
            ctx.pop_transform();
        }
        self.render_caret(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }
    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }
    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }
    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }
    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }
    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }
    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }
    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }
    fn participates_in_hit_testing(&self) -> bool {
        true
    }
    fn cursor_style(&self) -> Option<CursorStyle> {
        // Positionless fallback (callers without a point): treat as header.
        Some(if self.disabled {
            CursorStyle::NotAllowed
        } else {
            CursorStyle::Pointer
        })
    }

    fn cursor_style_at(&self, local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        if self.disabled {
            return Some(CursorStyle::NotAllowed);
        }
        // `local_pos` is element-local (0-origin), and `child_bounds` are also
        // element-local, so we can compare directly without any offset.
        // Pointer only over the header row; the expanded body is not a click target.
        //
        // We check only the Y axis: the body child may not fill the element's
        // full width (e.g. a content-hugging TextView), but the body *region*
        // always spans the full row height below the header. Any y at or below
        // the body's top edge is "in body territory" regardless of x.
        let in_header = match self.child_bounds.get(1) {
            Some(body) => local_pos.y < body.origin.y,
            None => true,
        };
        if in_header {
            Some(CursorStyle::Pointer)
        } else {
            None
        }
    }
    fn flexibility(&self) -> Flexibility {
        Flexibility::Fixed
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
    fn set_child_bound(&mut self, index: usize, bounds: Rect) {
        if let Some(slot) = self.child_bounds.get_mut(index) {
            *slot = bounds;
        }
    }
    fn element_id(&self) -> ElementId {
        self.id
    }
    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }
    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Focusable for DisclosureElement {
    fn focus_behavior(&self) -> FocusBehavior {
        if self.disabled {
            FocusBehavior::disabled()
        } else {
            FocusBehavior::focusable()
        }
    }
}

impl Lifecycle for DisclosureElement {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        self.expanded_dependency.detach();
    }

    fn on_mount(&mut self, ctx: &mut MountContext) {
        let scheduler = Arc::clone(ctx.scheduler());
        // Caret fraction feeds `render_caret` only — never layout — so the
        // controller fires on the Paint lane.
        let controller = AnimationController::new(
            &scheduler,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        // Seed the controller to the current collapsed/expanded state so the
        // first frame doesn't animate from zero.
        controller.set_value(self.caret_fraction as f64);
        let animation = controller.animation();
        // Observe the animation via the paint-only path so each tick repaints
        // this element from its cached primitives (no recompose/layout) — that's
        // what makes the caret rotate smoothly. `render_caret` reads
        // `controller.value()` live.
        self.caret_sub = ctx.observe(&animation, crate::frame::Lane::Paint);
        self.caret = Some(controller);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.caret_sub = None;
        self.caret = None;
    }
}

impl Accessible for DisclosureElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let expanded = self.expanded.try_get().unwrap_or(false);
        let mut node = AccessibilityNode::new(AccessibilityRole::Button)
            .element_id(self.id)
            .state(AccessibilityState {
                focused: self.focused.try_get().unwrap_or(false),
                expanded: Some(expanded),
                disabled: self.disabled,
                ..Default::default()
            })
            .action(AccessibilityAction::Press)
            .action(if expanded {
                AccessibilityAction::Collapse
            } else {
                AccessibilityAction::Expand
            });
        if let Some(name) = &self.name {
            node = node.name(name.clone());
        }
        Some(node)
    }

    /// The header (child 0) is the control's visual label. With an explicit
    /// `.name(...)` the projected node already carries that label, so the
    /// header subtree is pruned from the a11y tree — otherwise AT would
    /// announce the disclosure and then a redundant static-text repeat of
    /// the same string now that text projects automatically (audit C-039;
    /// SwiftUI / Compose merge the header run into the control the same
    /// way). Without an explicit name the header text stays projected as
    /// the only label source. The body (child 1) is always projected — a
    /// full semantic boundary would hide it, which is why Disclosure cannot
    /// use `is_semantic_boundary` like Button does.
    fn accessibility_child_hidden(&self, index: usize) -> bool {
        index == 0 && self.name.is_some()
    }
}

impl EventHandler for DisclosureElement {
    /// Capture-phase handler — runs when the Disclosure is an *ancestor* of the
    /// pointer target (e.g. the hit-test resolved to an interactive descendant
    /// inside the header such as a `SymbolView`). We update hover state here so
    /// the header highlight stays correct even when a child element is the
    /// deepest hit-test target.
    fn on_capture(
        &mut self,
        event: &InputEvent,
        _ctx: &EventContext,
        bounds: Rect,
    ) -> EventOutcome {
        match event {
            InputEvent::PointerEntered { x, y, .. } => {
                self.hovered
                    .set(self.pointer_in_header(Point::new(*x, *y), bounds));
                EventOutcome::ignored() // do NOT consume — let the target handle it too
            }
            InputEvent::MouseMoved { x, y, .. } => {
                self.hovered
                    .set(self.pointer_in_header(Point::new(*x, *y), bounds));
                EventOutcome::ignored()
            }
            InputEvent::MouseLeft { .. } => {
                self.hovered.set(false);
                EventOutcome::ignored()
            }
            _ => EventOutcome::ignored(),
        }
    }

    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::FocusGained { .. } => {
                self.focused.set(true);
                EventOutcome::handled()
            }
            InputEvent::FocusLost { .. } => {
                self.focused.set(false);
                EventOutcome::handled()
            }
            InputEvent::PointerEntered { x, y, .. } => {
                // Scope hover to the header row only — the body is not a hover
                // highlight target. Use `pointer_in_header` (Y-axis check) so
                // positions to the right of a narrow body child don't produce
                // a false hover highlight below the header row.
                self.hovered
                    .set(self.pointer_in_header(Point::new(*x, *y), bounds));
                EventOutcome::handled()
            }
            InputEvent::MouseMoved { x, y, .. } => {
                // Broadcast — don't consume so other elements keep receiving it.
                self.hovered
                    .set(self.pointer_in_header(Point::new(*x, *y), bounds));
                EventOutcome::ignored()
            }
            InputEvent::MouseLeft { .. } => {
                self.hovered.set(false);
                EventOutcome::handled()
            }
            InputEvent::Keyboard {
                event:
                    KeyboardEvent::Pressed {
                        key: Key::Named(NamedKey::Space | NamedKey::Enter),
                        ..
                    },
                ..
            } => self.toggle(),
            _ => EventOutcome::ignored(),
        }
    }

    fn on_gesture(&mut self, gesture: &Gesture, _ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match gesture {
            Gesture::Tap {
                button: MouseButton::Left,
                position,
                ..
            } => {
                // Scope the toggle to the HEADER region so taps that land on
                // interactive children inside the body fall through to them
                // (returning `ignored()` so the gesture keeps bubbling) instead
                // of collapsing the disclosure mid-press. See `tap_in_header`
                // for the coordinate-space reasoning.
                if self.tap_in_header(*position, bounds) {
                    self.toggle()
                } else {
                    EventOutcome::ignored()
                }
            }
            _ => EventOutcome::ignored(),
        }
    }
}

#[cfg(test)]
mod tests;
