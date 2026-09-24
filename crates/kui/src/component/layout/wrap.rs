//! `Wrap`: an axis-pure line-breaking layout.
//!
//! Mirrors Flutter's [`Wrap` widget](https://api.flutter.dev/flutter/widgets/Wrap-class.html).
//! Children are packed at their natural size along the main axis; when the
//! next child would exceed the parent's main-axis bound, the layout starts
//! a new line on the cross axis.
//!
//! Unlike [`Flex`](super::Flex) with `FlexWrap::Wrap`, `Wrap` has **no
//! grow/shrink semantics**: every child keeps its natural main-axis size,
//! and lines simply break. Use `Wrap` for tag chips, toolbar overflow,
//! image galleries, and other content where children should keep their
//! intrinsic size and the container's job is just to flow them.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::layout::{Wrap, WrapAlignment};
//! use kui::component::primitives::RectView;
//! use kui::style::Color;
//!
//! Wrap::horizontal((
//!     RectView::filled(Color::RED).size(50.0, 30.0),
//!     RectView::filled(Color::GREEN).size(80.0, 30.0),
//!     RectView::filled(Color::BLUE).size(60.0, 30.0),
//! ))
//! .spacing(8.0)
//! .run_spacing(4.0)
//! .alignment(WrapAlignment::Start);
//! ```

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::component::view_tuple::ViewTuple;
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, Rect, Size, SizeConstraint, Transform2D};
use crate::lifecycle::LifecycleContext;
use crate::render::RenderContext;

/// Main-axis distribution of items within a single line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WrapAlignment {
    /// Pack items at the line's leading edge (default).
    #[default]
    Start,
    /// Center items within the line's main-axis extent.
    Center,
    /// Pack items at the line's trailing edge.
    End,
    /// Distribute leftover main-axis space between items (none at ends).
    SpaceBetween,
    /// Distribute leftover main-axis space around items
    /// (half-spacing at the ends).
    SpaceAround,
    /// Distribute leftover main-axis space so all gaps are equal
    /// (including the ends).
    SpaceEvenly,
}

/// Cross-axis alignment of items within a single line.
///
/// Each line's cross-axis height is the max child size on that axis; smaller
/// children are aligned according to this policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WrapCrossAlignment {
    /// Anchor smaller children at the line's leading cross edge (default).
    #[default]
    Start,
    /// Center smaller children within the line's cross-axis extent.
    Center,
    /// Anchor smaller children at the line's trailing cross edge.
    End,
}

/// An axis-pure line-breaking layout.
#[derive(Debug, Clone)]
pub struct Wrap<C> {
    axis: Axis,
    spacing: f32,
    run_spacing: f32,
    alignment: WrapAlignment,
    cross_alignment: WrapCrossAlignment,
    children: C,
}

impl<C: ViewTuple> Wrap<C> {
    /// Construct a horizontally-flowing Wrap. Children pack left to right;
    /// lines break vertically.
    #[inline]
    pub fn horizontal(children: C) -> Self {
        Self {
            axis: Axis::Horizontal,
            spacing: 0.0,
            run_spacing: 0.0,
            alignment: WrapAlignment::Start,
            cross_alignment: WrapCrossAlignment::Start,
            children,
        }
    }

    /// Construct a vertically-flowing Wrap. Children pack top to bottom;
    /// lines break horizontally.
    #[inline]
    pub fn vertical(children: C) -> Self {
        Self {
            axis: Axis::Vertical,
            spacing: 0.0,
            run_spacing: 0.0,
            alignment: WrapAlignment::Start,
            cross_alignment: WrapCrossAlignment::Start,
            children,
        }
    }

    /// Set the inter-item gap along the main axis (between children in a line).
    #[inline]
    #[must_use]
    pub fn spacing(mut self, spacing: f32) -> Self {
        self.spacing = spacing;
        self
    }

    /// Set the inter-line gap along the cross axis (between lines).
    #[inline]
    #[must_use]
    pub fn run_spacing(mut self, run_spacing: f32) -> Self {
        self.run_spacing = run_spacing;
        self
    }

    /// Set the main-axis distribution within each line.
    #[inline]
    #[must_use]
    pub fn alignment(mut self, alignment: WrapAlignment) -> Self {
        self.alignment = alignment;
        self
    }

    /// Set the cross-axis alignment of items within each line.
    #[inline]
    #[must_use]
    pub fn cross_alignment(mut self, alignment: WrapCrossAlignment) -> Self {
        self.cross_alignment = alignment;
        self
    }
}

impl<C: ViewTuple> View for Wrap<C> {
    type Element = WrapElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        WrapElement {
            id: ElementId::new(),
            axis: self.axis,
            spacing: self.spacing,
            run_spacing: self.run_spacing,
            alignment: self.alignment,
            cross_alignment: self.cross_alignment,
            children: self.children.build_all(ctx),
            child_sizes: Vec::new(),
            child_bounds: Vec::new(),
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Container delegation (audit G1 step 3): same lift as the stacks —
    /// own replace/reorder escalates, otherwise the merged child outcome
    /// decides.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let axis_changed = element.axis != self.axis;
        let spacing_changed = (element.spacing - self.spacing).abs() > f32::EPSILON;
        let run_spacing_changed = (element.run_spacing - self.run_spacing).abs() > f32::EPSILON;
        let alignment_changed = element.alignment != self.alignment;
        let cross_alignment_changed = element.cross_alignment != self.cross_alignment;

        element.axis = self.axis;
        element.spacing = self.spacing;
        element.run_spacing = self.run_spacing;
        element.alignment = self.alignment;
        element.cross_alignment = self.cross_alignment;

        let result = self.children.rebuild_all_retaining(
            &mut element.children,
            &element.child_bounds,
            &mut element.retained,
            ctx,
        );

        let own = if axis_changed
            || spacing_changed
            || run_spacing_changed
            || alignment_changed
            || cross_alignment_changed
        {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        let outcome = if result.any_replaced || result.reordered {
            RebuildOutcome::StructureChanged
        } else {
            own.merge(result.outcome)
        };

        element.dirty.clear_rebuild();
        if outcome.any_change() {
            element.dirty.mark_layout();
        }
        outcome
    }
}

/// Element backing [`Wrap`].
pub struct WrapElement {
    id: ElementId,
    axis: Axis,
    spacing: f32,
    run_spacing: f32,
    alignment: WrapAlignment,
    cross_alignment: WrapCrossAlignment,
    children: Vec<ElementNode>,
    child_sizes: Vec<Size>,
    child_bounds: Vec<Rect>,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl WrapElement {
    /// Number of lines the most-recent layout produced.
    #[must_use]
    pub fn line_count(&self) -> usize {
        line_ranges_from_sizes(
            &self.child_sizes,
            self.axis,
            self.spacing,
            // We don't have available_main here — caller used the same
            // bound at layout time, so re-derive from cached bounds.
            self.child_bounds
                .iter()
                .map(|b| match self.axis {
                    Axis::Horizontal => b.origin.x + b.size.width,
                    Axis::Vertical => b.origin.y + b.size.height,
                })
                .fold(0.0_f32, f32::max),
        )
        .len()
    }
}

impl Element for WrapElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if self.children.is_empty() {
            self.child_sizes.clear();
            self.child_bounds.clear();
            return Size::ZERO;
        }

        // Derive the legacy per-axis constraint from the incoming box
        // constraints so the axis-pure wrap algorithm (entirely
        // `SizeConstraint`-based) is preserved: tight → Exact, bounded-loose →
        // AtMost, unbounded → Unconstrained.
        let width_constraint = axis_constraint(constraints.min.width, constraints.max.width);
        let height_constraint = axis_constraint(constraints.min.height, constraints.max.height);
        let (main_proposal, cross_proposal) = match self.axis {
            Axis::Horizontal => (width_constraint, height_constraint),
            Axis::Vertical => (height_constraint, width_constraint),
        };

        // === Measure children at natural main-axis size, bounded cross. ===
        // `ctx.layout_child` lays out each child's whole subtree, so the old
        // `layout_children` recursion is folded away — `layout` now just records
        // each child's LOCAL rect below.
        self.child_sizes.clear();
        self.child_sizes.reserve(self.children.len());
        let child_constraints = match self.axis {
            Axis::Horizontal => bc_from_constraints(SizeConstraint::Unconstrained, cross_proposal),
            Axis::Vertical => bc_from_constraints(cross_proposal, SizeConstraint::Unconstrained),
        };
        for child in &mut self.children {
            self.child_sizes
                .push(ctx.layout_child(child, child_constraints, true));
        }

        // === Compute line ranges (greedy line-breaking). ===
        let available_main = main_proposal.max_value().unwrap_or(f32::INFINITY);
        let ranges =
            line_ranges_from_sizes(&self.child_sizes, self.axis, self.spacing, available_main);

        // Per-line cross-axis heights and main-axis content totals.
        let mut line_cross: Vec<f32> = Vec::with_capacity(ranges.len());
        let mut line_main: Vec<f32> = Vec::with_capacity(ranges.len());
        for &(start, end) in &ranges {
            let item_count = end - start;
            let mut max_cross: f32 = 0.0;
            let mut sum_main: f32 = 0.0;
            for i in start..end {
                let (main, cross) = self.axis.unpack(self.child_sizes[i]);
                sum_main += main;
                max_cross = max_cross.max(cross);
            }
            sum_main += self.spacing * item_count.saturating_sub(1) as f32;
            line_main.push(sum_main);
            line_cross.push(max_cross);
        }

        // === Position children using alignment + cross_alignment. ===
        self.child_bounds.clear();
        self.child_bounds.resize(self.children.len(), Rect::ZERO);

        let mut cross_cursor: f32 = 0.0;
        for (line_idx, &(start, end)) in ranges.iter().enumerate() {
            let item_count = end - start;
            let line_cross_size = line_cross[line_idx];
            let line_main_size = line_main[line_idx];
            // For Start alignment we treat line_main as exact; for the
            // distribute alignments we use the bound.
            let bound = available_main.max(line_main_size);
            let leftover = (bound - line_main_size).max(0.0);

            let (main_start, between_extra) =
                main_alignment_offsets(self.alignment, leftover, item_count);

            let mut main_cursor = main_start;
            for i in start..end {
                let (child_main, child_cross) = self.axis.unpack(self.child_sizes[i]);
                let cross_offset = match self.cross_alignment {
                    WrapCrossAlignment::Start => 0.0,
                    WrapCrossAlignment::Center => (line_cross_size - child_cross) / 2.0,
                    WrapCrossAlignment::End => line_cross_size - child_cross,
                };
                let (x, y, w, h) = match self.axis {
                    Axis::Horizontal => (
                        main_cursor,
                        cross_cursor + cross_offset,
                        child_main,
                        child_cross,
                    ),
                    Axis::Vertical => (
                        cross_cursor + cross_offset,
                        main_cursor,
                        child_cross,
                        child_main,
                    ),
                };
                self.child_bounds[i] = Rect::from_xywh(x, y, w, h);
                main_cursor += child_main + self.spacing + between_extra;
            }
            cross_cursor += line_cross_size;
            if line_idx + 1 < ranges.len() {
                cross_cursor += self.run_spacing;
            }
        }

        let intrinsic_main = line_main.iter().copied().fold(0.0_f32, f32::max);
        let intrinsic_cross = cross_cursor;
        let total = self.axis.pack(intrinsic_main, intrinsic_cross);

        self.dirty.needs_layout = false;
        constraints.constrain(total)
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        self.retained.render(ctx);
        for (child, bounds) in self.children.iter().zip(self.child_bounds.iter()) {
            ctx.push_transform(Transform2D::from_translation(bounds.origin));
            child.render_culled(ctx, bounds.size);
            ctx.pop_transform();
        }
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
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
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

impl Lifecycle for WrapElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for WrapElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let is_mouse_moved = matches!(event, InputEvent::MouseMoved { .. });

        if is_mouse_moved {
            for (child, child_bounds) in self.children.iter_mut().zip(self.child_bounds.iter()) {
                let absolute = Rect::from_xywh(
                    bounds.origin.x + child_bounds.origin.x,
                    bounds.origin.y + child_bounds.origin.y,
                    child_bounds.size.width,
                    child_bounds.size.height,
                );
                let outcome = child.on_event(event, ctx, absolute);
                if outcome.is_handled() {
                    return outcome;
                }
            }
            return EventOutcome::ignored();
        }

        let local_pos = match event {
            InputEvent::MouseButton { x, y, .. } => {
                Some((*x - bounds.origin.x, *y - bounds.origin.y))
            }
            _ => None,
        };

        for (child, child_bounds) in self.children.iter_mut().zip(self.child_bounds.iter()) {
            if let Some((lx, ly)) = local_pos
                && !child_bounds.contains((lx, ly).into())
            {
                continue;
            }
            let absolute = Rect::from_xywh(
                bounds.origin.x + child_bounds.origin.x,
                bounds.origin.y + child_bounds.origin.y,
                child_bounds.size.width,
                child_bounds.size.height,
            );
            let outcome = child.on_event(event, ctx, absolute);
            if outcome.is_handled() {
                return outcome;
            }
        }
        EventOutcome::ignored()
    }
}

// ============================================================================
// Pure helpers
// ============================================================================

/// Recover the legacy per-axis [`SizeConstraint`] from a `[min, max]` box axis,
/// so the axis-pure wrap algorithm keeps its `SizeConstraint`-based reasoning:
/// tight → `Exact(max)`, bounded-but-loose → `AtMost(max)`, unbounded →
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

/// Build [`BoxConstraints`] from a per-axis width/height [`SizeConstraint`]:
/// `Exact(v)` pins both bounds, `AtMost(v)` is loose `[0, v]`, and
/// `Unconstrained` is unbounded `[0, ∞]`. Inverse of the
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

/// Greedy line-breaking: walk children in order, packing each into the
/// current line until the next child + `spacing` would exceed `available_main`.
///
/// Returns a list of `[start, end)` index ranges, one per line. The first
/// child on each line is always placed (overflow tolerated) so that a
/// single oversized child doesn't produce an empty line.
fn line_ranges_from_sizes(
    sizes: &[Size],
    axis: Axis,
    spacing: f32,
    available_main: f32,
) -> Vec<(usize, usize)> {
    if sizes.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut line_main = 0.0_f32;
    for (i, size) in sizes.iter().enumerate() {
        let main = axis.extract(*size);
        let next_main = if i == start {
            main
        } else {
            line_main + spacing + main
        };
        if i > start && next_main > available_main + f32::EPSILON {
            ranges.push((start, i));
            start = i;
            line_main = main;
        } else {
            line_main = next_main;
        }
    }
    ranges.push((start, sizes.len()));
    ranges
}

/// Compute `(main_axis_start_offset, per_item_gap_extra)` for a line, given
/// the chosen alignment and the leftover main-axis space.
fn main_alignment_offsets(
    alignment: WrapAlignment,
    leftover: f32,
    item_count: usize,
) -> (f32, f32) {
    if item_count == 0 || leftover <= 0.0 {
        return (0.0, 0.0);
    }
    match alignment {
        WrapAlignment::Start => (0.0, 0.0),
        WrapAlignment::Center => (leftover / 2.0, 0.0),
        WrapAlignment::End => (leftover, 0.0),
        WrapAlignment::SpaceBetween => {
            if item_count <= 1 {
                (0.0, 0.0)
            } else {
                (0.0, leftover / (item_count - 1) as f32)
            }
        }
        WrapAlignment::SpaceAround => {
            let slot = leftover / item_count as f32;
            (slot / 2.0, slot)
        }
        WrapAlignment::SpaceEvenly => {
            let slot = leftover / (item_count + 1) as f32;
            (slot, slot)
        }
    }
}

#[cfg(test)]
mod tests;
