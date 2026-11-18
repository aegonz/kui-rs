//! Frame wrapper for explicit sizing constraints.

use crate::component::ElementNode;
use crate::lifecycle::LifecycleContext;
use std::sync::Arc;

use crate::animation::{AnimatedField, AnimationChannel, Transaction};
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{
    Alignment, Axis, BoxConstraints, FlexItemStyle, Flexibility, Point, Rect, Size, SizeConstraint,
};
use crate::reactive::DirtyRegistry;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::responsive::StyleContext;
use crate::scheduler::SchedulerBinding;

/// How a Frame sizes itself on a given axis.
///
/// Replaces the older `Option<f32>` field where `Some(f32::INFINITY)` was a
/// sentinel meaning "fill." With this enum the intent is explicit at the
/// type level, and `wants_fill` no longer pattern-matches on a magic float.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FrameSize {
    /// No size specified by this Frame; the child's intrinsic size flows
    /// through, clamped by the parent's `BoxConstraints`. The
    /// `FrameSize::Unconstrained` axis maps to an unbounded constraint
    /// (`max == ∞`).
    #[default]
    Unconstrained,
    /// A specific, finite size in points. The layout pass clamps against
    /// `min_*` / `max_*` and the parent's proposal.
    Fixed(f32),
    /// Stretch to whatever the parent ultimately resolves on this axis.
    /// Inside a Stack, this is honored via `wants_fill(axis)` and the
    /// cross-axis fill pass. Inside a Flex parent, use
    /// `.flex(grow, shrink, basis)` instead — `Fill` alone does not
    /// produce flex growth.
    Fill,
}

impl FrameSize {
    /// Returns the finite, animatable target for this size, if any.
    /// `Unconstrained` and `Fill` have no animatable target.
    #[inline]
    fn finite(self) -> Option<f32> {
        match self {
            Self::Fixed(value) if value.is_finite() => Some(value),
            _ => None,
        }
    }
}

/// A wrapper that applies explicit size constraints to its child.
///
/// Frame can set fixed sizes, minimum sizes, maximum sizes, or any combination.
///
/// # Example
///
/// ```ignore
/// // Fixed size
/// Frame::new(Text::new("Hello"))
///     .width(100.0)
///     .height(50.0)
///
/// // Min/max constraints
/// Frame::new(content)
///     .min_width(50.0)
///     .max_width(200.0)
///
/// // Fill available space
/// Frame::new(content)
///     .fill()
///
/// // Shrinkable when overflow
/// Frame::new(content)
///     .shrinkable(50.0)  // Can shrink to minimum 50px
/// ```
#[derive(Debug, Clone)]
pub struct Frame<V> {
    /// The wrapped view.
    child: V,
    /// How this frame sizes itself horizontally.
    width: FrameSize,
    /// How this frame sizes itself vertically.
    height: FrameSize,
    /// Minimum width constraint.
    min_width: Option<f32>,
    /// Minimum height constraint.
    min_height: Option<f32>,
    /// Maximum width constraint.
    max_width: Option<f32>,
    /// Maximum height constraint.
    max_height: Option<f32>,
    /// Content alignment within the frame.
    alignment: Alignment,
    /// Custom flexibility override. If None, flexibility is computed automatically.
    custom_flexibility: Option<Flexibility>,
}

impl<V: View> Frame<V> {
    /// Create a new frame wrapping a view.
    #[inline]
    pub fn new(child: V) -> Self {
        Self {
            child,
            width: FrameSize::Unconstrained,
            height: FrameSize::Unconstrained,
            min_width: None,
            min_height: None,
            max_width: None,
            max_height: None,
            alignment: Alignment::CENTER,
            custom_flexibility: None,
        }
    }

    /// Set a fixed width.
    #[inline]
    pub fn width(mut self, width: f32) -> Self {
        self.width = FrameSize::Fixed(width);
        self
    }

    /// Set a fixed height.
    #[inline]
    pub fn height(mut self, height: f32) -> Self {
        self.height = FrameSize::Fixed(height);
        self
    }

    /// Set both width and height.
    #[inline]
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.width = FrameSize::Fixed(width);
        self.height = FrameSize::Fixed(height);
        self
    }

    /// Set minimum width.
    #[inline]
    pub fn min_width(mut self, min_width: f32) -> Self {
        self.min_width = Some(min_width);
        self
    }

    /// Set minimum height.
    #[inline]
    pub fn min_height(mut self, min_height: f32) -> Self {
        self.min_height = Some(min_height);
        self
    }

    /// Set maximum width.
    ///
    /// Caps the reported layout size. Does **not** clip rendering — children
    /// can draw past the bound. Use `.clipped()` (or wrap in `ScrollView`)
    /// when the child's draw output must be bounded too.
    #[inline]
    pub fn max_width(mut self, max_width: f32) -> Self {
        self.max_width = Some(max_width);
        self
    }

    /// Set maximum height.
    ///
    /// Caps the reported layout size. Does **not** clip rendering — children
    /// can draw past the bound. Use `.clipped()` (or wrap in `ScrollView`)
    /// when the child's draw output must be bounded too.
    #[inline]
    pub fn max_height(mut self, max_height: f32) -> Self {
        self.max_height = Some(max_height);
        self
    }

    /// Set content alignment within the frame.
    ///
    /// Accepts any type that can be converted to Alignment, including:
    /// - `Alignment` constants (e.g., `Alignment::TOP_LEADING`)
    /// - `HorizontalAlignment` (uses center vertical)
    /// - `VerticalAlignment` (uses center horizontal)
    /// - `Align2` for backwards compatibility
    #[inline]
    pub fn alignment(mut self, alignment: impl Into<Alignment>) -> Self {
        self.alignment = alignment.into();
        self
    }

    /// Fill the parent's resolved size on both axes.
    ///
    /// Composes with a Stack's cross-axis fill pass via `wants_fill(axis)`.
    /// Inside a `Flex` parent, prefer `.flex(grow, shrink, basis)`; `Fill`
    /// alone does not produce flex growth.
    #[inline]
    pub fn fill(mut self) -> Self {
        self.width = FrameSize::Fill;
        self.height = FrameSize::Fill;
        self
    }

    /// Fill the parent's resolved horizontal size.
    #[inline]
    pub fn fill_width(mut self) -> Self {
        self.width = FrameSize::Fill;
        self
    }

    /// Fill the parent's resolved vertical size.
    #[inline]
    pub fn fill_height(mut self) -> Self {
        self.height = FrameSize::Fill;
        self
    }

    /// Make this frame shrinkable when overflow occurs.
    ///
    /// When the total size of children in a stack exceeds available space,
    /// shrinkable frames can be compressed to fit, respecting the minimum size.
    ///
    /// # Arguments
    ///
    /// * `min_size` - The minimum size this frame can shrink to
    ///
    /// # Example
    ///
    /// ```ignore
    /// Frame::new(content).shrinkable(50.0)  // Can shrink to minimum 50px
    /// ```
    #[inline]
    pub fn shrinkable(mut self, min_size: f32) -> Self {
        self.custom_flexibility = Some(Flexibility::shrinkable(min_size));
        self
    }

    /// Make this frame shrinkable with custom priority.
    ///
    /// Higher priority means this frame shrinks before lower priority frames.
    #[inline]
    pub fn shrinkable_with_priority(mut self, min_size: f32, priority: u8) -> Self {
        self.custom_flexibility = Some(Flexibility::shrinkable_with_priority(min_size, priority));
        self
    }

    /// Make this frame both flexible (can grow) and shrinkable (can shrink).
    #[inline]
    pub fn flexible_shrinkable(mut self, min_size: f32) -> Self {
        self.custom_flexibility = Some(Flexibility::flexible_shrinkable(min_size));
        self
    }

    /// Set a custom flexibility for this frame.
    #[inline]
    pub fn flexibility(mut self, flexibility: Flexibility) -> Self {
        self.custom_flexibility = Some(flexibility);
        self
    }
}

impl<V: View> View for Frame<V> {
    type Element = FrameElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        FrameElement {
            id: ElementId::new(),
            child: crate::component::ElementNode::from_view(&self.child, ctx),
            width: self.width,
            animated_width: finite_dimension_field(self.width),
            height: self.height,
            animated_height: finite_dimension_field(self.height),
            min_width: self.min_width,
            min_height: self.min_height,
            max_width: self.max_width,
            max_height: self.max_height,
            alignment: self.alignment,
            child_size: Size::ZERO,
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
            custom_flexibility: self.custom_flexibility,
            scheduler: None,
            dirty_registry: None,
            cache_key_version: 0,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): a `Frame` rebuild changes
    /// only its own sizing fields (content-level) and forwards its
    /// child's outcome — it never restructures the tree except when the
    /// child's TYPE switches (element replacement, structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let flexibility_changed = element.custom_flexibility != self.custom_flexibility;
        let constraints_changed = element.width != self.width
            || element.height != self.height
            || element.min_width != self.min_width
            || element.min_height != self.min_height
            || element.max_width != self.max_width
            || element.max_height != self.max_height
            || element.alignment != self.alignment
            || flexibility_changed;

        if constraints_changed {
            element.invalidate_layout();
        }

        let tx = ctx.transaction();
        let width_moved = update_dimension_field(
            &mut element.animated_width,
            element.width,
            self.width,
            &tx,
            element.scheduler.as_ref(),
            element.dirty_registry.as_ref(),
            element.id,
        );
        let height_moved = update_dimension_field(
            &mut element.animated_height,
            element.height,
            self.height,
            &tx,
            element.scheduler.as_ref(),
            element.dirty_registry.as_ref(),
            element.id,
        );
        // STATE-10, Frame half (KUI v2 V1-D20): a Layout-lane field that
        // snapped or retargeted moves the laid-out size even when the
        // authored value is unchanged.
        let dimension_moved = width_moved || height_moved;
        if dimension_moved && !constraints_changed {
            element.invalidate_layout();
        }
        element.width = self.width;
        element.height = self.height;
        element.min_width = self.min_width;
        element.min_height = self.min_height;
        element.max_width = self.max_width;
        element.max_height = self.max_height;
        element.alignment = self.alignment;
        element.custom_flexibility = self.custom_flexibility;

        // Use the outcome-preserving reconcile to clear child dirty
        // flags AND forward the child's structural signal.
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            let own = if constraints_changed || dimension_moved {
                RebuildOutcome::ContentChanged
            } else {
                RebuildOutcome::NoChange
            };
            own.merge(child_outcome)
        } else {
            // Type mismatch - unmount old, build new
            let old = std::mem::replace(
                &mut element.child,
                Reconciler::build_settled(&self.child, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            element.invalidate_layout();
            RebuildOutcome::StructureChanged
        };

        // Clear our own dirty flag after rebuild completes
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`Frame`].
pub struct FrameElement {
    id: ElementId,
    child: ElementNode,
    /// How this frame sizes itself horizontally.
    pub(crate) width: FrameSize,
    animated_width: Option<AnimatedField<f32>>,
    /// How this frame sizes itself vertically.
    pub(crate) height: FrameSize,
    animated_height: Option<AnimatedField<f32>>,
    /// Minimum width constraint.
    pub(crate) min_width: Option<f32>,
    /// Minimum height constraint.
    pub(crate) min_height: Option<f32>,
    /// Maximum width constraint.
    pub(crate) max_width: Option<f32>,
    /// Maximum height constraint.
    pub(crate) max_height: Option<f32>,
    alignment: Alignment,
    child_size: Size,
    child_bounds: Rect,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
    /// Custom flexibility override.
    custom_flexibility: Option<Flexibility>,
    /// Cached at [`Self::on_mount`] so rebuild can attach a freshly-
    /// constructed dimension field (when an axis flips from `Auto`/`Fill`
    /// → `Fixed`) without re-entering `MountContext`.
    scheduler: Option<Arc<SchedulerBinding>>,
    dirty_registry: Option<Arc<DirtyRegistry>>,
    /// Version of layout-affecting state. Bumped on every constraint,
    /// alignment, flexibility, or child-swap change, and when rebuilding a
    /// dimension field retargets or snaps its laid-out value even if its
    /// authored constraint is unchanged. The Frame layout cache
    /// is not active yet (see the comment in `Element::layout`); this version
    /// and `invalidate_layout` are in place so a future cache can land without
    /// a separate refactor, and so the invariant stays under test.
    cache_key_version: u64,
}

impl FrameElement {
    fn child_axis_constraint(
        &self,
        size: FrameSize,
        min: Option<f32>,
        max: Option<f32>,
        proposed: SizeConstraint,
    ) -> SizeConstraint {
        if matches!(size, FrameSize::Fixed(_)) {
            // layout-v2: a fixed frame axis proposes a LOOSE (`AtMost`)
            // constraint, not a tight `Exact`. The frame's OWN size is still the
            // fixed value (computed via `compute_dimension`), and the child is
            // still visually STRETCHED to fill it through
            // `should_stretch_child_axis`. The MEASUREMENT, however, must stay
            // loose so an intrinsically-sized child — a Button / TextField /
            // Circle that treats an `Exact` as a CEILING and reports a smaller
            // natural size — is not forced to the frame size, which would trip
            // the owner's `constrain(returned) == returned` invariant. A
            // fill-capable child still fills to the loose max, so its measured
            // and stretched size are unchanged.
            return SizeConstraint::AtMost(self.compute_dimension(size, min, max, 0.0, proposed));
        }

        max.map(SizeConstraint::AtMost).unwrap_or(proposed)
    }

    fn should_stretch_child_axis(size: FrameSize) -> bool {
        !matches!(size, FrameSize::Unconstrained)
    }

    fn compute_dimension(
        &self,
        size: FrameSize,
        min: Option<f32>,
        max: Option<f32>,
        child_size: f32,
        proposed: SizeConstraint,
    ) -> f32 {
        let mut value = match size {
            FrameSize::Unconstrained => child_size,
            FrameSize::Fixed(v) => v,
            // Fill: take the proposed slot. Without a bounded proposal,
            // fall back to the child's natural size — a Stack's cross-axis
            // fill pass picks this up via `wants_fill` and re-proposes
            // `Exact(cross_size)` on the second pass.
            FrameSize::Fill => match proposed {
                SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
                SizeConstraint::Unconstrained => child_size,
            },
        };

        if let Some(min) = min {
            value = value.max(min);
        }
        if let Some(max) = max {
            value = value.min(max);
        }

        // Resolve against proposal. Treat `Exact(v)` like `AtMost(v)`: a
        // child that has computed a smaller natural size should be allowed
        // to stay smaller — only `Fill` (handled above) explicitly opts
        // into filling the parent's slot. Older behaviour returned `v`
        // unconditionally for `Exact`, which made every descendant Frame
        // stretch to fill an `Exact` parent proposal — e.g. an `Exact(800)`
        // cross from an outer stack would stretch the login card to the
        // full window height instead of leaving the ZStack free to centre it.
        match proposed {
            SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => value.min(v),
            SizeConstraint::Unconstrained => value,
        }
    }

    fn effective_width(&self) -> FrameSize {
        if let Some(field) = self.animated_width.as_ref() {
            return FrameSize::Fixed(field.value());
        }
        self.width
    }

    fn effective_height(&self) -> FrameSize {
        if let Some(field) = self.animated_height.as_ref() {
            return FrameSize::Fixed(field.value());
        }
        self.height
    }

    /// Bump the cache key version and mark layout dirty.
    ///
    /// Called when constraints, alignment, flexibility, or the child subtree
    /// change, and when rebuilding an animated dimension retargets or snaps
    /// its laid-out value. An unchanged authored width or height can still
    /// snap an in-flight animation and must invalidate layout. Mirrors
    /// `StackElement::invalidate_layout`. The cache itself is not active yet;
    /// see `Element::layout`.
    #[inline]
    pub fn invalidate_layout(&mut self) {
        self.cache_key_version = self.cache_key_version.wrapping_add(1);
        self.dirty.mark_layout();
    }
}

impl Element for FrameElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Recover the legacy per-axis `SizeConstraint`s from the incoming box
        // constraints so the frame's `SizeConstraint`-based sizing math is
        // preserved verbatim.
        let width_proposal = axis_constraint(constraints.min.width, constraints.max.width);
        let height_proposal = axis_constraint(constraints.min.height, constraints.max.height);

        let width = self.effective_width();
        let height = self.effective_height();

        // First, measure child with our constraints applied
        let child_constraints = bc_from_constraints(
            self.child_axis_constraint(width, self.min_width, self.max_width, width_proposal),
            self.child_axis_constraint(height, self.min_height, self.max_height, height_proposal),
        );

        self.child_size = ctx.layout_child(&mut self.child, child_constraints, true);

        // Compute our size with constraints
        let width = self.compute_dimension(
            width,
            self.min_width,
            self.max_width,
            self.child_size.width,
            width_proposal,
        );

        let height = self.compute_dimension(
            height,
            self.min_height,
            self.max_height,
            self.child_size.height,
            height_proposal,
        );

        let own = constraints.constrain(Size::new(width, height));

        // Re-arrange a stretched, fill-capable child's CONTENT within the
        // resolved box. The measurement above is intentionally LOOSE
        // (`AtMost`) so an intrinsically-sized child reports its natural size
        // (see `child_axis_constraint`) — but that means a content-hugging
        // container (e.g. an `HStack` of text under a taller `.frame_height`)
        // arranged its subtree against its small natural size and would render
        // pinned to the top of the stretched frame. The old two-phase
        // `layout_children` re-ran the child's arrange pass against the
        // stretched bounds; the single-pass model folds that back in here by
        // re-laying the child out at a tight `Exact` on each stretched axis
        // where the child measured SMALLER than the frame and is NOT a
        // ceiling-sizing control. A `Stack`/`ZStack` (and `Padding`-wrapped
        // stacks) honor the tight constraint — their `layout` ends with
        // `constraints.constrain(...)` — and re-center their content. Ceiling
        // controls (`Button`, and a `TextField`'s height) are skipped: they
        // deliberately return their sub-max intrinsic size under a tight
        // proposal (ADR-027) and center their OWN content, so re-proposing
        // `Exact` would trip the owner's `constrain(returned) == returned`
        // invariant. Their footprint is still stretched below.
        let restretch_w = Self::should_stretch_child_axis(self.effective_width())
            && self.child_size.width + 0.5 < own.width
            && !self.child.ceilings_axis(Axis::Horizontal);
        let restretch_h = Self::should_stretch_child_axis(self.effective_height())
            && self.child_size.height + 0.5 < own.height
            && !self.child.ceilings_axis(Axis::Vertical);
        if restretch_w || restretch_h {
            let lo = |c: SizeConstraint| match c {
                SizeConstraint::Exact(v) => v,
                _ => 0.0,
            };
            let hi = |c: SizeConstraint| match c {
                SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
                SizeConstraint::Unconstrained => f32::INFINITY,
            };
            // Re-use the original loose per-axis constraint on any axis we are
            // NOT stretching, so only the stretched axis changes (a tight
            // `Exact(own)`); the child re-runs its arrange pass against the
            // full box on that axis and keeps its natural size on the other.
            let orig_w = self.child_axis_constraint(
                self.effective_width(),
                self.min_width,
                self.max_width,
                width_proposal,
            );
            let orig_h = self.child_axis_constraint(
                self.effective_height(),
                self.min_height,
                self.max_height,
                height_proposal,
            );
            let wc = if restretch_w {
                (own.width, own.width)
            } else {
                (lo(orig_w), hi(orig_w))
            };
            let hc = if restretch_h {
                (own.height, own.height)
            } else {
                (lo(orig_h), hi(orig_h))
            };
            let restretch = BoxConstraints::new(Size::new(wc.0, hc.0), Size::new(wc.1, hc.1));
            self.child_size = ctx.layout_child(&mut self.child, restretch, true);
        }

        // Single pass: position the child within our resolved box. Explicit
        // frame axes define the child's viewport; otherwise align based on the
        // child's measured size. `ctx.layout_child` already laid the child's
        // subtree out, so we only record the LOCAL child bounds (read by
        // render + hit-test).
        let child_width = if Self::should_stretch_child_axis(self.effective_width()) {
            own.width
        } else {
            self.child_size.width
        };
        let child_height = if Self::should_stretch_child_axis(self.effective_height()) {
            own.height
        } else {
            self.child_size.height
        };
        let stretched_size = Size::new(child_width, child_height);
        let local_bounds = Rect::new(Point::ZERO, own);
        self.child_bounds = self.alignment.align_rect(stretched_size, local_bounds);

        own
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        use crate::layout::Transform2D;
        self.retained.render(ctx);
        // Push transform to position child within frame
        ctx.push_transform(Transform2D::from_translation(self.child_bounds.origin));
        self.child.render_culled(ctx, self.child_bounds.size);
        ctx.pop_transform();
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

    fn flexibility(&self) -> Flexibility {
        // Use custom flexibility if set
        if let Some(flex) = self.custom_flexibility {
            return flex;
        }
        if matches!(self.width, FrameSize::Fill) || matches!(self.height, FrameSize::Fill) {
            Flexibility::Expandable
        } else {
            Flexibility::Fixed
        }
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        // Static field, not animated overrides — animation only ever yields
        // finite values, so it can never represent a `Fill` intent.
        match axis {
            Axis::Horizontal => matches!(self.width, FrameSize::Fill),
            Axis::Vertical => matches!(self.height, FrameSize::Fill),
        }
    }

    fn ceilings_axis(&self, axis: Axis) -> bool {
        // A `Fixed`/`Fill` axis fills its proposal (its `compute_dimension`
        // result is `constrain`ed into the resolved box), so it is NOT a
        // ceiling. An `Unconstrained` axis passes the child's intrinsic size
        // through — so the ceiling property is the child's. This is what stops
        // a nested `Frame` (e.g. `Button.frame_height(h).frame_width(w)`, which
        // desugars to two stacked frames) from re-proposing a tight `Exact` to
        // an inner frame wrapping a ceiling control on the inner frame's
        // unconstrained axis.
        let size = match axis {
            Axis::Horizontal => self.effective_width(),
            Axis::Vertical => self.effective_height(),
        };
        match size {
            FrameSize::Unconstrained => self.child.ceilings_axis(axis),
            FrameSize::Fixed(_) | FrameSize::Fill => false,
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn flex_item_style(&self, ctx: &StyleContext) -> Option<FlexItemStyle> {
        let child_style = self.child.flex_item_style(ctx);
        if child_style.is_none()
            && self.min_width.is_none()
            && self.max_width.is_none()
            && self.min_height.is_none()
            && self.max_height.is_none()
        {
            return None;
        }

        let mut style = child_style.unwrap_or_default();
        style.min_width = style.min_width.or(self.min_width);
        style.max_width = style.max_width.or(self.max_width);
        style.min_height = style.min_height.or(self.min_height);
        style.max_height = style.max_height.or(self.max_height);
        Some(style)
    }
}

fn finite_dimension_field(size: FrameSize) -> Option<AnimatedField<f32>> {
    size.finite().map(AnimatedField::new)
}

/// Recover the legacy per-axis [`SizeConstraint`] from a `[min, max]` box axis,
/// so the frame's sizing math keeps its `SizeConstraint`-based reasoning: tight
/// → `Exact(max)`, bounded-but-loose → `AtMost(max)`, unbounded →
/// `Unconstrained`.
fn axis_constraint(min: f32, max: f32) -> SizeConstraint {
    if !max.is_finite() {
        SizeConstraint::Unconstrained
    } else if (max - min).abs() < 0.001 {
        SizeConstraint::Exact(max)
    } else {
        SizeConstraint::AtMost(max)
    }
}

/// Build child [`BoxConstraints`] from a per-axis width/height
/// [`SizeConstraint`]: `Exact(v)` pins both bounds, `AtMost(v)` is loose
/// `[0, v]`, and `Unconstrained` is unbounded `[0, ∞]`. Inverse of the
/// [`BoxConstraints::from_proposed`] mapping the child measurement used before.
fn bc_from_constraints(wc: SizeConstraint, hc: SizeConstraint) -> BoxConstraints {
    let lo = |c: SizeConstraint| match c {
        SizeConstraint::Exact(v) => v,
        _ => 0.0,
    };
    let hi = |c: SizeConstraint| match c {
        SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
        SizeConstraint::Unconstrained => f32::INFINITY,
    };
    BoxConstraints::new(Size::new(lo(wc), lo(hc)), Size::new(hi(wc), hi(hc)))
}

/// Retarget, create or drop a Layout-lane dimension field. Returns whether
/// the caller must invalidate layout: a changed target, a snap of the
/// in-flight value, a new field or a removed one. A snap can move the
/// laid-out value while `old == new`, so this result is independent of the
/// authored constraint comparison. Advancing animation ticks are marked by
/// the field's Layout-lane registration.
fn update_dimension_field(
    field: &mut Option<AnimatedField<f32>>,
    old: FrameSize,
    new: FrameSize,
    transaction: &Transaction,
    scheduler: Option<&Arc<SchedulerBinding>>,
    registry: Option<&Arc<DirtyRegistry>>,
    id: ElementId,
) -> bool {
    match (field.as_mut(), old.finite(), new.finite()) {
        (Some(field), Some(_), Some(new_value)) => field.set_target_attaching(
            new_value,
            transaction.effective_animation(AnimationChannel::Layout),
            scheduler,
            registry.map(|registry| (registry, id)),
            crate::frame::Lane::Layout,
            crate::frame::Activity::Essential,
        ),
        (_, _, Some(new_value)) => {
            // An element holds its scheduler from its mount to its unmount.
            *field = Some(AnimatedField::new(new_value).owner_mounted(scheduler.is_some()));
            true
        }
        _ => field.take().is_some(),
    }
}

impl Lifecycle for FrameElement {
    fn on_mount(&mut self, ctx: &mut crate::lifecycle::MountContext) {
        // Width / height animations are layout-affecting: the
        // controller's registration fires on the Layout lane.
        if let Some(field) = self.animated_width.as_mut() {
            field.attach_if_pending(
                ctx,
                crate::frame::Lane::Layout,
                crate::frame::Activity::Essential,
            );
        }
        if let Some(field) = self.animated_height.as_mut() {
            field.attach_if_pending(
                ctx,
                crate::frame::Lane::Layout,
                crate::frame::Activity::Essential,
            );
        }
        self.scheduler = Some(Arc::clone(ctx.scheduler()));
        self.dirty_registry = ctx.dirty_registry().cloned();
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        if let Some(field) = self.animated_width.as_mut() {
            field.detach();
        }
        if let Some(field) = self.animated_height.as_mut() {
            field.detach();
        }
        self.scheduler = None;
        self.dirty_registry = None;
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for FrameElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let is_mouse_moved = matches!(event, InputEvent::MouseMoved { .. });

        // Pass ABSOLUTE child bounds to child's on_event
        let absolute_child_bounds = Rect::new(
            Point::new(
                bounds.origin.x + self.child_bounds.origin.x,
                bounds.origin.y + self.child_bounds.origin.y,
            ),
            self.child_bounds.size,
        );

        // MouseMoved is always forwarded so children can clear hover state.
        if is_mouse_moved {
            return self.child.on_event(event, ctx, absolute_child_bounds);
        }

        // Convert screen coordinates to local for hit testing against local child_bounds
        let in_bounds = match event {
            InputEvent::MouseButton { x, y, .. } => {
                let local_pos = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
                self.child_bounds.contains(local_pos)
            }
            _ => true,
        };

        if in_bounds {
            self.child.on_event(event, ctx, absolute_child_bounds)
        } else {
            EventOutcome::ignored()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::{AnimationSpec, Transaction};
    use crate::component::EventTimestamp;
    use crate::component::primitives::{Empty, RectView};
    use crate::component::traits::Element;
    use crate::composites::{Button, ButtonElement};
    use crate::environment::Environment;
    use crate::lifecycle::MountContext;
    use std::time::Duration;

    #[tokio::test]
    async fn mounting_a_fixed_frame_allocates_no_animation_state() {
        use crate::alloc_counter::AllocSnapshot;
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let mut ctx = h.build_context(&env);
        let mut frame = Frame::new(Empty).width(20.0).height(30.0).build(&mut ctx);
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), h.scheduler.clone())
            .with_dirty_registry(h.registry.clone());
        mount.set_current_element_id(Some(frame.id));
        let before = AllocSnapshot::current_thread();
        Lifecycle::on_mount(&mut frame, &mut mount);
        let delta = AllocSnapshot::current_thread().delta_since(before);
        eprintln!(
            "Frame mount: {} allocations, {} bytes",
            delta.allocs, delta.alloc_bytes
        );
        assert!(!frame.animated_width.as_ref().unwrap().is_attached());
        assert!(!frame.animated_height.as_ref().unwrap().is_attached());
        assert_eq!(delta.allocs, 0);
    }

    #[derive(Clone, Copy)]
    struct ProposalProbe {
        desired: Size,
    }

    impl ProposalProbe {
        fn new(desired: Size) -> Self {
            Self { desired }
        }
    }

    struct ProposalProbeElement {
        desired: Size,
        last_width: SizeConstraint,
        last_height: SizeConstraint,
        id: ElementId,
    }

    impl View for ProposalProbe {
        type Element = ProposalProbeElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            ProposalProbeElement {
                desired: self.desired,
                last_width: SizeConstraint::Unconstrained,
                last_height: SizeConstraint::Unconstrained,
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            let changed = element.desired != self.desired;
            element.desired = self.desired;
            changed
        }
    }

    impl Element for ProposalProbeElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            // layout-v2: the probe receives `BoxConstraints`; recover the
            // per-axis `SizeConstraint` the frame's sizing math derives (the same
            // mapping prod uses via `axis_constraint`) so the assertions on
            // `last_width` / `last_height` keep exercising the frame's child
            // proposal contract.
            self.last_width = axis_constraint(constraints.min.width, constraints.max.width);
            self.last_height = axis_constraint(constraints.min.height, constraints.max.height);
            constraints.constrain(self.desired)
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    #[test]
    fn test_frame_new() {
        let frame = Frame::new(Empty);
        assert_eq!(frame.width, FrameSize::Unconstrained);
        assert_eq!(frame.height, FrameSize::Unconstrained);
    }

    #[test]
    fn frame_size_default_is_auto() {
        assert_eq!(FrameSize::default(), FrameSize::Unconstrained);
    }

    #[test]
    fn fill_width_sets_size_to_fill() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = Frame::new(Empty).fill_width().build(&mut ctx);
        assert_eq!(element.width, FrameSize::Fill);
        assert_eq!(element.height, FrameSize::Unconstrained);
        assert!(Element::wants_fill(&element, Axis::Horizontal));
        assert!(!Element::wants_fill(&element, Axis::Vertical));
    }

    #[test]
    fn auto_frame_passes_child_size_through() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let frame = Frame::new(RectView::new().size(40.0, 30.0));
        let mut element = frame.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(500.0, 500.0)),
            &mut layout_ctx,
        );
        assert_eq!(size.width, 40.0);
        assert_eq!(size.height, 30.0);
    }

    #[test]
    fn fill_under_unconstrained_proposal_falls_back_to_child() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let frame = Frame::new(RectView::new().size(40.0, 30.0)).fill_width();
        let mut element = frame.build(&mut build_ctx);

        let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
        // Without a bounded proposal, Fill collapses to the child's natural
        // size — the Stack cross-axis fill pass picks up `wants_fill` and
        // re-proposes Exact(cross_size) on a second measurement.
        assert_eq!(size.width, 40.0);
        assert!(Element::wants_fill(&element, Axis::Horizontal));
    }

    #[test]
    fn fill_under_exact_proposal_returns_proposal() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let frame = Frame::new(RectView::new().size(40.0, 30.0)).fill_width();
        let mut element = frame.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            bc_from_constraints(SizeConstraint::Exact(200.0), SizeConstraint::AtMost(400.0)),
            &mut layout_ctx,
        );
        assert_eq!(size.width, 200.0);
    }

    #[tokio::test]
    async fn optional_width_field_animates_after_late_insert() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Frame::new(Empty).build(&mut ctx);
        let h = crate::test_redraw::test_redraw_harness();
        let mut mount_ctx =
            MountContext::new(tokio::runtime::Handle::current(), h.scheduler.clone());
        let scheduler = h.scheduler;
        crate::component::AnyElement::on_mount(&mut element, &mut mount_ctx);

        // No fixed width on first build, so no animatable field.
        assert!(element.animated_width.is_none());
        assert_eq!(scheduler.registration_stats().firing(), 0);

        Frame::new(Empty)
            .width(40.0)
            .rebuild(&mut element, &mut ctx);
        assert!(element.animated_width.is_some());

        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        Frame::new(Empty)
            .width(80.0)
            .rebuild(&mut element, &mut ctx);

        let field = element.animated_width.as_ref().expect("field");
        assert!(field.is_animating());
        // Width is layout-affecting, so its controller registers on the
        // Layout lane.
        assert_eq!(scheduler.registration_stats().firing(), 1);
        assert_eq!(scheduler.registration_stats().layout, 1);
    }

    // A width that appears while the frame is on screen is laid out with it.
    // A later animated change that nothing can run lands at once: held for a
    // replay, it would restart from a width the screen has already left.
    #[tokio::test]
    async fn a_width_that_appears_on_a_mounted_frame_holds_no_replay() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let mut ctx = h.build_context(&env);
        let mut element = Frame::new(Empty).build(&mut ctx);
        let mut mount_ctx =
            MountContext::new(tokio::runtime::Handle::current(), h.scheduler.clone());
        crate::component::AnyElement::on_mount(&mut element, &mut mount_ctx);
        Frame::new(Empty)
            .width(40.0)
            .rebuild(&mut element, &mut ctx);

        element.scheduler = None;
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        Frame::new(Empty)
            .width(80.0)
            .rebuild(&mut element, &mut ctx);
        let field = element.animated_width.as_ref().expect("field");
        assert_eq!(field.value(), 80.0);
        assert!(!field.is_animating());
    }

    fn mounted_animating_frame(
        h: &crate::test_redraw::TestRedrawHarness,
        env: &Environment,
    ) -> FrameElement {
        let mut ctx = h.build_context(env);
        let mut element = Frame::new(RectView::new()).width(100.0).build(&mut ctx);
        let mut mount_ctx =
            MountContext::new(tokio::runtime::Handle::current(), h.scheduler.clone())
                .with_dirty_registry(h.registry.clone());
        mount_ctx.set_current_element_id(Some(element.id));
        crate::component::AnyElement::on_mount(&mut element, &mut mount_ctx);
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let _ = Frame::new(RectView::new())
            .width(200.0)
            .rebuild(&mut element, &mut ctx);
        element
    }

    fn laid_out_width(element: &mut FrameElement, env: &Environment) -> f32 {
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, env, &transaction);
        Element::layout(
            element,
            bc_from_constraints(SizeConstraint::AtMost(400.0), SizeConstraint::AtMost(400.0)),
            &mut layout_ctx,
        )
        .width
    }

    /// STATE-10, Frame half (KUI v2 V1-D20): a Layout-lane width animation
    /// attributes a relayout to the frame on every tick, interpolates, and
    /// settles at its target without a resize.
    #[tokio::test]
    async fn an_animated_width_relays_every_tick_and_settles_without_a_resize() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let mut element = mounted_animating_frame(&h, &env);
        let t0 = h.scheduler.current_frame_time();
        let _ = h.scheduler.fire_at(t0);
        assert_eq!(
            laid_out_width(&mut element, &env),
            100.0,
            "the anchor tick reports zero elapsed"
        );
        let _ = h.registry.drain_layout_changed();
        let _ = h.scheduler.fire_at(t0 + Duration::from_millis(48));
        assert!(
            h.registry.is_layout_changed(element.id),
            "each Layout-lane tick attributes a relayout to the frame"
        );
        let mid = laid_out_width(&mut element, &env);
        assert!(
            mid > 100.0 && mid < 200.0,
            "mid-flight width interpolates, got {mid}"
        );
        let _ = h.scheduler.fire_at(t0 + Duration::from_millis(100));
        assert_eq!(laid_out_width(&mut element, &env), 200.0);
        assert_eq!(
            h.scheduler.registration_stats().firing(),
            0,
            "the finished run stops firing"
        );
    }

    /// STATE-10, Frame half: a rebuild that snaps an in-flight width moves the
    /// laid-out size, so it must report a layout change. V0 reported
    /// NoChange, and the cached width stayed wrong indefinitely.
    #[tokio::test]
    async fn an_in_flight_width_snap_reports_a_layout_change() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let mut element = mounted_animating_frame(&h, &env);
        let t0 = h.scheduler.current_frame_time();
        let _ = h.scheduler.fire_at(t0);
        let _ = h.scheduler.fire_at(t0 + Duration::from_millis(48));
        let mut ctx = h.build_context(&env);
        ctx.set_transaction(Transaction::default());
        element.dirty.clear_layout();
        let version_before_snap = element.cache_key_version;
        let outcome = Frame::new(RectView::new())
            .width(200.0)
            .rebuild_outcome(&mut element, &mut ctx);
        assert!(outcome.any_change(), "a snap moves the laid-out width");
        assert!(element.dirty.needs_layout(), "the snap invalidates layout");
        assert_eq!(
            element.cache_key_version,
            version_before_snap.wrapping_add(1)
        );
        assert_eq!(laid_out_width(&mut element, &env), 200.0);
    }

    /// A height snap has the same cache invalidation contract as width,
    /// including when the authored target remains unchanged.
    #[tokio::test]
    async fn an_in_flight_height_snap_reports_a_layout_change() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let mut ctx = h.build_context(&env);
        let mut element = Frame::new(RectView::new()).height(100.0).build(&mut ctx);
        let mut mount_ctx =
            MountContext::new(tokio::runtime::Handle::current(), h.scheduler.clone())
                .with_dirty_registry(h.registry.clone());
        mount_ctx.set_current_element_id(Some(element.id));
        crate::component::AnyElement::on_mount(&mut element, &mut mount_ctx);
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let _ = Frame::new(RectView::new())
            .height(200.0)
            .rebuild(&mut element, &mut ctx);
        let t0 = h.scheduler.current_frame_time();
        let _ = h.scheduler.fire_at(t0);
        let _ = h.scheduler.fire_at(t0 + Duration::from_millis(48));
        assert!(
            matches!(element.effective_height(), FrameSize::Fixed(height) if height > 100.0 && height < 200.0)
        );

        ctx.set_transaction(Transaction::default());
        element.dirty.clear_layout();
        let version_before_snap = element.cache_key_version;
        let outcome = Frame::new(RectView::new())
            .height(200.0)
            .rebuild_outcome(&mut element, &mut ctx);
        assert!(outcome.any_change(), "a snap moves the laid-out height");
        assert!(element.dirty.needs_layout(), "the snap invalidates layout");
        assert_eq!(
            element.cache_key_version,
            version_before_snap.wrapping_add(1)
        );

        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        let size = Element::layout(
            &mut element,
            bc_from_constraints(SizeConstraint::AtMost(400.0), SizeConstraint::AtMost(400.0)),
            &mut layout_ctx,
        );
        assert_eq!(size.height, 200.0);
    }

    #[test]
    fn test_frame_size() {
        let frame = Frame::new(Empty).size(100.0, 50.0);
        assert_eq!(frame.width, FrameSize::Fixed(100.0));
        assert_eq!(frame.height, FrameSize::Fixed(50.0));
    }

    #[test]
    fn test_frame_constraints() {
        let frame = Frame::new(Empty)
            .min_width(10.0)
            .max_width(100.0)
            .min_height(20.0)
            .max_height(200.0);

        assert_eq!(frame.min_width, Some(10.0));
        assert_eq!(frame.max_width, Some(100.0));
        assert_eq!(frame.min_height, Some(20.0));
        assert_eq!(frame.max_height, Some(200.0));
    }

    #[test]
    fn test_frame_fill() {
        let frame = Frame::new(Empty).fill();
        assert_eq!(frame.width, FrameSize::Fill);
        assert_eq!(frame.height, FrameSize::Fill);
    }

    #[test]
    fn test_frame_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let frame = Frame::new(Empty).size(100.0, 50.0);
        let element = frame.build(&mut ctx);

        assert_eq!(element.width, FrameSize::Fixed(100.0));
        assert_eq!(element.height, FrameSize::Fixed(50.0));
    }

    #[test]
    fn test_frame_layout_fixed_size() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let frame = Frame::new(Empty).size(100.0, 50.0);
        let mut element = frame.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        assert_eq!(size.width, 100.0);
        assert_eq!(size.height, 50.0);
    }

    #[test]
    fn fixed_width_is_proposed_to_child_and_used_as_child_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let frame = Frame::new(ProposalProbe::new(Size::new(600.0, 20.0))).width(120.0);
        let mut element = frame.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(500.0, 100.0)),
            &mut layout_ctx,
        );

        let child = element
            .child
            .as_any()
            .downcast_ref::<ProposalProbeElement>()
            .expect("expected probe child");
        // layout-v2: a fixed frame axis now proposes a LOOSE `AtMost(120)` to
        // its child (was a tight `Exact(120)`) so an intrinsically-sized child
        // is not force-stretched and the owner's constrain-invariant holds. The
        // frame's own width is still the fixed 120 and the child is still
        // stretched to it (asserted below).
        assert_eq!(child.last_width, SizeConstraint::AtMost(120.0));
        assert_eq!(child.last_height, SizeConstraint::AtMost(100.0));
        assert_eq!(size.width, 120.0);

        // layout-v2: single-pass `layout` already positioned the child, so the
        // child bounds are readable straight from the element (the old
        // `layout_children` second pass is gone).
        assert_eq!(element.child_bounds.size.width, 120.0);
    }

    #[test]
    fn fixed_width_child_proposal_respects_frame_max_width() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let frame = Frame::new(ProposalProbe::new(Size::new(600.0, 20.0)))
            .width(200.0)
            .max_width(100.0);
        let mut element = frame.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(500.0, 100.0)),
            &mut layout_ctx,
        );

        let child = element
            .child
            .as_any()
            .downcast_ref::<ProposalProbeElement>()
            .expect("expected probe child");
        // layout-v2: fixed frame axis proposes LOOSE `AtMost` (capped at the
        // resolved max_width=100), not a tight `Exact`. See the sibling test's
        // note. The frame's resolved width is still 100.
        assert_eq!(child.last_width, SizeConstraint::AtMost(100.0));
        assert_eq!(size.width, 100.0);
    }

    #[test]
    fn test_frame_layout_fill() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let frame = Frame::new(Empty).fill();
        let mut element = frame.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 150.0)),
            &mut layout_ctx,
        );
        assert_eq!(size.width, 200.0);
        assert_eq!(size.height, 150.0);
    }

    #[test]
    fn test_frame_layout_min_max() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let frame = Frame::new(RectView::new().size(10.0, 10.0))
            .min_width(50.0)
            .max_width(100.0);
        let mut element = frame.build(&mut build_ctx);

        // Child is 10x10, but min_width forces 50
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        assert_eq!(size.width, 50.0);
    }

    #[test]
    fn test_frame_flexibility_fixed_by_default() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let frame = Frame::new(Empty);
        let element = frame.build(&mut ctx);

        assert_eq!(Element::flexibility(&element), Flexibility::Fixed);
    }

    #[test]
    fn test_frame_flexibility_expandable_when_fill() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let frame = Frame::new(Empty).fill();
        let element = frame.build(&mut ctx);

        assert_eq!(Element::flexibility(&element), Flexibility::Expandable);
    }

    #[test]
    fn test_frame_flexibility_expandable_when_fill_width() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let frame = Frame::new(Empty).fill_width();
        let element = frame.build(&mut ctx);

        assert_eq!(Element::flexibility(&element), Flexibility::Expandable);
    }

    #[test]
    fn test_frame_flexibility_expandable_when_fill_height() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let frame = Frame::new(Empty).fill_height();
        let element = frame.build(&mut ctx);

        assert_eq!(Element::flexibility(&element), Flexibility::Expandable);
    }

    #[test]
    fn test_frame_flexibility_fixed_when_finite_size() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let frame = Frame::new(Empty).size(100.0, 50.0);
        let element = frame.build(&mut ctx);

        assert_eq!(Element::flexibility(&element), Flexibility::Fixed);
    }

    #[test]
    fn test_frame_shrinkable() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let frame = Frame::new(Empty).shrinkable(50.0);
        let element = frame.build(&mut ctx);

        let flex = Element::flexibility(&element);
        assert!(flex.is_shrinkable());
        assert!((flex.min_size() - 50.0).abs() < 0.001);
    }

    #[test]
    fn test_frame_shrinkable_with_priority() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let frame = Frame::new(Empty).shrinkable_with_priority(30.0, 200);
        let element = frame.build(&mut ctx);

        let flex = Element::flexibility(&element);
        assert!(flex.is_shrinkable());
        assert_eq!(flex.shrink_priority(), 200);
        assert!((flex.min_size() - 30.0).abs() < 0.001);
    }

    #[test]
    fn test_frame_flexible_shrinkable() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let frame = Frame::new(Empty).flexible_shrinkable(20.0);
        let element = frame.build(&mut ctx);

        let flex = Element::flexibility(&element);
        assert!(flex.is_flexible());
        assert!(flex.is_shrinkable());
        assert!((flex.min_size() - 20.0).abs() < 0.001);
    }

    #[test]
    fn test_frame_custom_flexibility_override() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        // Even with fill(), custom flexibility should override.
        let frame = Frame::new(Empty).fill().flexibility(Flexibility::Fixed);
        let element = frame.build(&mut ctx);

        assert_eq!(Element::flexibility(&element), Flexibility::Fixed);
    }

    #[test]
    fn test_frame_rebuild_detects_flexibility_change() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let frame = Frame::new(Empty);
        let mut element = frame.build(&mut ctx);

        // Rebuild with shrinkable
        let frame_shrinkable = Frame::new(Empty).shrinkable(50.0);
        let changed = frame_shrinkable.rebuild(&mut element, &mut ctx);
        assert!(changed, "Rebuild should detect flexibility change");

        let flex = Element::flexibility(&element);
        assert!(flex.is_shrinkable());
    }

    #[test]
    fn frame_invalidate_layout_bumps_version_and_marks_dirty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);

        let mut element = Frame::new(Empty).size(80.0, 60.0).build(&mut build_ctx);
        let initial_version = element.cache_key_version;

        element.invalidate_layout();

        assert_eq!(element.cache_key_version, initial_version.wrapping_add(1));
        assert!(element.dirty.needs_layout());
    }

    #[test]
    fn frame_constraint_rebuild_bumps_cache_key_version() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);

        let mut element = Frame::new(Empty).size(80.0, 60.0).build(&mut build_ctx);
        let initial_version = element.cache_key_version;

        Frame::new(Empty)
            .size(120.0, 60.0)
            .rebuild(&mut element, &mut build_ctx);

        assert_eq!(element.cache_key_version, initial_version.wrapping_add(1));
        assert!(element.dirty.needs_layout());
    }

    #[test]
    fn frame_unchanged_rebuild_does_not_bump_cache_key_version() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);

        let mut element = Frame::new(Empty).size(80.0, 60.0).build(&mut build_ctx);
        let initial_version = element.cache_key_version;

        Frame::new(Empty)
            .size(80.0, 60.0)
            .rebuild(&mut element, &mut build_ctx);

        assert_eq!(element.cache_key_version, initial_version);
    }

    #[test]
    fn test_frame_mouse_move_outside_clears_child_hover() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Frame::new(Button::text("Hover")).size(140.0, 70.0);
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
        // layout-v2: single-pass `layout` already positioned the child.

        let child = element.child_bounds;
        let inside_x = child.origin.x + child.size.width * 0.5;
        let inside_y = child.origin.y + child.size.height * 0.5;

        crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::MouseMoved {
                x: inside_x,
                y: inside_y,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        {
            let child = element
                .child
                .as_any_mut()
                .downcast_mut::<ButtonElement>()
                .expect("expected framed child button");
            assert!(child.is_hovered());
        }

        crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::MouseMoved {
                x: -2.0,
                y: -2.0,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        {
            let child = element
                .child
                .as_any_mut()
                .downcast_mut::<ButtonElement>()
                .expect("expected framed child button");
            assert!(!child.is_hovered());
        }
    }

    #[test]
    fn content_hugging_hstack_centers_vertically_in_taller_frame() {
        use crate::component::layout::{HStack, HStackElement};
        use crate::component::primitives::TextView;

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        // A content-hugging row of text under a frame TALLER than the text's
        // intrinsic line height. Regression: the single-pass frame port
        // measured the row loosely (so it returned its ~line-height natural
        // size and arranged its text at y≈0), then stretched the slot to 40 —
        // leaving the text pinned to the TOP. The fix re-lays the fill-capable
        // row out at the stretched height so its own cross-axis CENTER
        // alignment positions the text in the middle of the 40px frame.
        let frame = Frame::new(HStack::new((TextView::new("Hi").font_size(12.0),))).height(40.0);
        let mut element = frame.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        assert_eq!(size.height, 40.0, "frame keeps its fixed height");

        // The frame stretches the child's FOOTPRINT to the full 40px height.
        assert!(
            (element.child_bounds.size.height - 40.0).abs() < 0.5,
            "child footprint height={} expected 40 (stretched)",
            element.child_bounds.size.height,
        );

        // The HStack re-arranged its single text child against the stretched
        // 40px box, so the text's LOCAL y within the row is centered, not ~0.
        let hstack = element
            .child
            .as_any()
            .downcast_ref::<HStackElement>()
            .expect("frame child is the HStack");
        let text_bounds = hstack.cached_child_bounds()[0];
        let text_height = text_bounds.size.height;
        let expected_y = (40.0 - text_height) / 2.0;
        assert!(
            text_height > 0.0 && expected_y > 5.0,
            "sanity: text_height={text_height}, expected_y={expected_y}",
        );
        assert!(
            (text_bounds.origin.y - expected_y).abs() < 1.0,
            "text y={} expected ~{} (centered in 40px frame), NOT pinned to top",
            text_bounds.origin.y,
            expected_y,
        );
    }

    #[test]
    fn ceiling_sizing_button_keeps_stretched_footprint_in_fixed_frame() {
        // The discriminator's other arm: a ceiling-sizing control
        // (`Button`) under a fixed frame LARGER than its intrinsic size keeps
        // the full stretched footprint (the frame must NOT re-propose `Exact`
        // and shrink it to the control's intrinsic size — that is the
        // login/modal regression the `ceilings_axis` gate prevents). The
        // button centers its own content internally.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        // Frame is bigger than the button's intrinsic min size on both axes.
        let frame = Frame::new(Button::text("Hi")).size(200.0, 80.0);
        let mut element = frame.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(400.0, 400.0)),
            &mut layout_ctx,
        );
        assert_eq!(size, Size::new(200.0, 80.0));
        // Footprint stays stretched to the full frame on both axes.
        assert!(
            (element.child_bounds.size.width - 200.0).abs() < 0.5
                && (element.child_bounds.size.height - 80.0).abs() < 0.5,
            "button footprint={:?} expected 200x80 (stretched, not shrunk to intrinsic)",
            element.child_bounds.size,
        );
    }
}
