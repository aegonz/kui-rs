//! `LazyVGrid` and `GridItem`: a column-template grid layout.
//!
//! Mirrors SwiftUI's `LazyVGrid` semantics, with three column kinds:
//!
//! - [`GridItem::Fixed`] takes an exact width.
//! - [`GridItem::Flexible`] fills remaining space, clamped to a `[min, max]`
//!   range. Flexible columns share the leftover width equally.
//! - [`GridItem::Adaptive`] is a wildcard that expands into as many physical
//!   columns of `min` width as fit in the available space (clamped to `max`).
//!
//! This first version is **eager**: every child is built and measured even
//! when offscreen. True virtualization (only build cells that are visible
//! inside a parent `ScrollView`) is a separate, larger piece of work and
//! is deferred to a follow-up. The eager version covers the common
//! settings-grid / dashboard / form use case.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::component::view_tuple::ViewTuple;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::render::RenderContext;

/// A column template for [`LazyVGrid`].
///
/// `Fixed` and `Flexible` each represent exactly one physical column.
/// `Adaptive` is a wildcard that expands into one or more physical columns
/// at layout time, packing as many `min`-width columns as fit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridItem {
    /// Exact column width in points. Doesn't grow or shrink.
    Fixed(f32),
    /// Column width in `[min, max]`, sharing leftover space equally with
    /// other `Flexible` columns.
    Flexible {
        /// Minimum column width.
        min: f32,
        /// Maximum column width. Use `f32::INFINITY` for "no upper bound".
        max: f32,
    },
    /// Wildcard that expands to multiple columns of `min` width each
    /// (clamped to `max`). The number of physical columns is computed
    /// from available width at layout time.
    Adaptive {
        /// Minimum width per generated column.
        min: f32,
        /// Maximum width per generated column.
        max: f32,
    },
}

impl GridItem {
    /// `Fixed(width)` shorthand.
    #[inline]
    pub const fn fixed(width: f32) -> Self {
        Self::Fixed(width)
    }

    /// `Flexible` with sensible defaults: `min = 10, max = INFINITY`.
    #[inline]
    pub const fn flexible() -> Self {
        Self::Flexible {
            min: 10.0,
            max: f32::INFINITY,
        }
    }

    /// `Flexible` with a specific minimum.
    #[inline]
    pub const fn flexible_min(min: f32) -> Self {
        Self::Flexible {
            min,
            max: f32::INFINITY,
        }
    }

    /// `Flexible` with a `[min, max]` clamp.
    #[inline]
    pub const fn flexible_range(min: f32, max: f32) -> Self {
        Self::Flexible { min, max }
    }

    /// `Adaptive` with `[min, INFINITY]`.
    #[inline]
    pub const fn adaptive(min: f32) -> Self {
        Self::Adaptive {
            min,
            max: f32::INFINITY,
        }
    }

    /// `Adaptive` with a `[min, max]` clamp per generated column.
    #[inline]
    pub const fn adaptive_range(min: f32, max: f32) -> Self {
        Self::Adaptive { min, max }
    }
}

/// A column-template grid.
#[derive(Debug, Clone)]
pub struct LazyVGrid<C> {
    columns: Vec<GridItem>,
    children: C,
    column_spacing: f32,
    row_spacing: f32,
}

impl<C: ViewTuple> LazyVGrid<C> {
    /// Build a grid with the given column template and children.
    /// Spacing defaults to zero on both axes.
    #[inline]
    pub fn new(columns: Vec<GridItem>, children: C) -> Self {
        Self {
            columns,
            children,
            column_spacing: 0.0,
            row_spacing: 0.0,
        }
    }

    /// Set both row and column spacing in one call.
    #[inline]
    pub fn spacing(mut self, spacing: f32) -> Self {
        self.column_spacing = spacing;
        self.row_spacing = spacing;
        self
    }

    /// Horizontal gap between columns.
    #[inline]
    pub fn column_spacing(mut self, spacing: f32) -> Self {
        self.column_spacing = spacing;
        self
    }

    /// Vertical gap between rows.
    #[inline]
    pub fn row_spacing(mut self, spacing: f32) -> Self {
        self.row_spacing = spacing;
        self
    }
}

impl<C: ViewTuple> View for LazyVGrid<C> {
    type Element = LazyVGridElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        LazyVGridElement {
            id: ElementId::new(),
            columns: self.columns.clone(),
            column_spacing: self.column_spacing,
            row_spacing: self.row_spacing,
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
        let columns_changed = element.columns != self.columns;
        let column_spacing_changed = element.column_spacing != self.column_spacing;
        let row_spacing_changed = element.row_spacing != self.row_spacing;

        element.columns = self.columns.clone();
        element.column_spacing = self.column_spacing;
        element.row_spacing = self.row_spacing;

        let result = self.children.rebuild_all_retaining(
            &mut element.children,
            &element.child_bounds,
            &mut element.retained,
            ctx,
        );

        let own = if columns_changed || column_spacing_changed || row_spacing_changed {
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

/// Element backing [`LazyVGrid`].
pub struct LazyVGridElement {
    id: ElementId,
    columns: Vec<GridItem>,
    column_spacing: f32,
    row_spacing: f32,
    children: Vec<ElementNode>,
    child_sizes: Vec<Size>,
    child_bounds: Vec<Rect>,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl LazyVGridElement {
    /// Number of physical columns the most-recent layout resolved to.
    #[inline]
    pub fn resolved_column_count(&self) -> usize {
        resolve_columns(
            &self.columns,
            available_width_estimate(&self.child_bounds),
            self.column_spacing,
        )
        .len()
    }
}

impl Element for LazyVGridElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Resolve column widths from the template.
        let available_width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            0.0
        };
        let column_widths = resolve_columns(&self.columns, available_width, self.column_spacing);

        if column_widths.is_empty() || self.children.is_empty() {
            self.child_sizes.clear();
            self.child_bounds.clear();
            return constraints.constrain(Size::ZERO);
        }

        let num_cols = column_widths.len();
        let num_rows = self.children.len().div_ceil(num_cols);

        // Measure children at their column's exact width with unconstrained
        // height (tight width, unbounded height). The owner lays out and
        // caches each child's subtree.
        self.child_sizes.clear();
        self.child_sizes.reserve(self.children.len());

        let mut row_heights: Vec<f32> = vec![0.0; num_rows];
        for (i, child) in self.children.iter_mut().enumerate() {
            let col = i % num_cols;
            let row = i / num_cols;
            let child_constraints = BoxConstraints::new(
                Size::new(column_widths[col], 0.0),
                Size::new(column_widths[col], f32::INFINITY),
            );
            let size = ctx.layout_child(child, child_constraints, true);
            self.child_sizes.push(size);
            row_heights[row] = row_heights[row].max(size.height);
        }

        // Compute child positions in local space.
        self.child_bounds.clear();
        self.child_bounds.reserve(self.children.len());

        // Pre-compute column x offsets.
        let mut column_x: Vec<f32> = Vec::with_capacity(num_cols);
        let mut x = 0.0_f32;
        for (idx, &w) in column_widths.iter().enumerate() {
            column_x.push(x);
            x += w;
            if idx + 1 < num_cols {
                x += self.column_spacing;
            }
        }
        let total_width = x;

        // Pre-compute row y offsets.
        let mut row_y: Vec<f32> = Vec::with_capacity(num_rows);
        let mut y = 0.0_f32;
        for (idx, &h) in row_heights.iter().enumerate() {
            row_y.push(y);
            y += h;
            if idx + 1 < num_rows {
                y += self.row_spacing;
            }
        }
        let total_height = y;

        for (i, &size) in self.child_sizes.iter().enumerate() {
            let col = i % num_cols;
            let row = i / num_cols;
            self.child_bounds.push(Rect::from_xywh(
                column_x[col],
                row_y[row],
                size.width,
                size.height,
            ));
        }

        self.dirty.needs_layout = false;
        constraints.constrain(Size::new(total_width, total_height))
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        use crate::layout::Transform2D;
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

/// Pure helper that resolves a column template into the final list of
/// physical column widths given an `available_width` and `column_spacing`.
///
/// Algorithm:
/// 1. Each `Fixed(w)` slot contributes `w` and one column.
/// 2. Each `Flexible{min, max}` slot contributes `min` initially and one column.
/// 3. Each `Adaptive{min, max}` template is replaced with K physical columns,
///    where K is the largest integer such that K columns of `min` width plus
///    `(K-1) * column_spacing` fit alongside the other slots' minimums.
///    Each generated column starts at `min`, and shares leftover space with
///    Flexible columns, clamped to `max`.
/// 4. Leftover width (after minimums + spacing + Adaptive expansion) is
///    distributed equally among Flexible columns and the columns generated
///    by Adaptive, clamped per-column to that template's `max`.
///
/// Returns the resolved per-column widths, in physical column order.
fn resolve_columns(template: &[GridItem], available_width: f32, spacing: f32) -> Vec<f32> {
    if template.is_empty() {
        return Vec::new();
    }

    let physical = expand_physical_columns(template, available_width, spacing);
    let n = physical.len();
    let total_spacing = spacing * (n.saturating_sub(1) as f32);
    let mut widths = initial_column_widths(&physical, available_width, total_spacing);
    redistribute_clamped_width(&physical, &mut widths, available_width, total_spacing);
    widths
}

/// Per-physical-column descriptor for [`resolve_columns`]: which
/// template kind produced it, and the `(min, max)` width budget.
#[derive(Clone, Copy)]
enum PhysicalColumnKind {
    Fixed,
    Flexible,
    Adaptive,
}

/// Step 1: expand each [`GridItem`] in `template` into one or more
/// physical columns. `Adaptive` templates pack as many min-width
/// columns as fit in their share of the budget; `Fixed` / `Flexible`
/// produce one column each.
fn expand_physical_columns(
    template: &[GridItem],
    available_width: f32,
    spacing: f32,
) -> Vec<(PhysicalColumnKind, f32, f32)> {
    let mut non_adaptive_min_total = 0.0_f32;
    let mut adaptive_count = 0_usize;
    for item in template {
        match *item {
            GridItem::Fixed(w) => non_adaptive_min_total += w,
            GridItem::Flexible { min, .. } => non_adaptive_min_total += min,
            GridItem::Adaptive { .. } => adaptive_count += 1,
        }
    }

    // Spacing for the non-adaptive "base" of one column per slot.
    let base_spacing = spacing * (template.len().saturating_sub(1) as f32);
    let adaptive_budget = (available_width - non_adaptive_min_total - base_spacing).max(0.0);
    let adaptive_per_template = if adaptive_count == 0 {
        0.0
    } else {
        adaptive_budget / adaptive_count as f32
    };

    let mut physical: Vec<(PhysicalColumnKind, f32, f32)> = Vec::with_capacity(template.len());
    for item in template {
        match *item {
            GridItem::Fixed(w) => physical.push((PhysicalColumnKind::Fixed, w, w)),
            GridItem::Flexible { min, max } => {
                physical.push((PhysicalColumnKind::Flexible, min, max));
            }
            GridItem::Adaptive { min, max } => {
                // Pack as many `min`-width columns into this template's
                // budget as fit, accounting for inter-column spacing.
                //   N * min + (N - 1) * spacing <= template_budget
                //   N <= (template_budget + spacing) / (min + spacing)
                let columns = if min > 0.0 {
                    (((adaptive_per_template + spacing) / (min + spacing)).floor() as usize).max(1)
                } else {
                    1
                };
                for _ in 0..columns {
                    physical.push((PhysicalColumnKind::Adaptive, min, max));
                }
            }
        }
    }
    physical
}

/// Step 2: distribute the leftover width (after fixed + per-column
/// minimums + spacing) equally among Flexible / Adaptive columns,
/// clamping each to its `max`. Fixed columns get their declared width.
fn initial_column_widths(
    physical: &[(PhysicalColumnKind, f32, f32)],
    available_width: f32,
    total_spacing: f32,
) -> Vec<f32> {
    let fixed_total: f32 = physical
        .iter()
        .filter_map(|(kind, min, _)| match kind {
            PhysicalColumnKind::Fixed => Some(*min),
            _ => None,
        })
        .sum();
    let flex_min_total: f32 = physical
        .iter()
        .filter_map(|(kind, min, _)| match kind {
            PhysicalColumnKind::Flexible | PhysicalColumnKind::Adaptive => Some(*min),
            _ => None,
        })
        .sum();
    let leftover = (available_width - fixed_total - flex_min_total - total_spacing).max(0.0);
    let flex_count = physical
        .iter()
        .filter(|(kind, _, _)| !matches!(kind, PhysicalColumnKind::Fixed))
        .count();

    physical
        .iter()
        .map(|(kind, min, max)| match kind {
            PhysicalColumnKind::Fixed => *min,
            PhysicalColumnKind::Flexible | PhysicalColumnKind::Adaptive => {
                let share = if flex_count == 0 {
                    0.0
                } else {
                    leftover / flex_count as f32
                };
                (min + share).min(*max)
            }
        })
        .collect()
}

/// Step 3: any width that was clamped by `max` in step 2 leaves the
/// container under-filled. Redistribute that residual evenly among the
/// columns that can still grow (Flexible / Adaptive whose width is
/// below their declared `max`). One pass is enough in typical cases.
fn redistribute_clamped_width(
    physical: &[(PhysicalColumnKind, f32, f32)],
    widths: &mut [f32],
    available_width: f32,
    total_spacing: f32,
) {
    let flex_count = physical
        .iter()
        .filter(|(kind, _, _)| !matches!(kind, PhysicalColumnKind::Fixed))
        .count();
    if flex_count == 0 {
        return;
    }
    let used: f32 = widths.iter().sum::<f32>() + total_spacing;
    let unused = (available_width - used).max(0.0);
    if unused <= 0.0 {
        return;
    }
    let growable: Vec<usize> = (0..widths.len())
        .filter(|&i| {
            !matches!(physical[i].0, PhysicalColumnKind::Fixed) && widths[i] < physical[i].2
        })
        .collect();
    if growable.is_empty() {
        return;
    }
    let extra = unused / growable.len() as f32;
    for i in growable {
        widths[i] = (widths[i] + extra).min(physical[i].2);
    }
}

#[inline]
fn available_width_estimate(child_bounds: &[Rect]) -> f32 {
    child_bounds
        .iter()
        .map(|b| b.origin.x + b.size.width)
        .fold(0.0_f32, f32::max)
}

impl Lifecycle for LazyVGridElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for LazyVGridElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let is_mouse_moved = matches!(event, InputEvent::MouseMoved { .. });

        // Forward MouseMoved unconditionally so descendants can clear hover state.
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

        // Hit-test pointer events against child cells.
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
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::RectView;
    use crate::environment::Environment;
    use crate::style::Color;

    fn approx(a: f32, b: f32) {
        assert!(
            (a - b).abs() < 0.01,
            "expected {a} ≈ {b} (diff = {})",
            (a - b).abs()
        );
    }

    #[test]
    fn resolve_two_fixed_columns() {
        let widths = resolve_columns(&[GridItem::fixed(60.0), GridItem::fixed(40.0)], 200.0, 10.0);
        assert_eq!(widths, vec![60.0, 40.0]);
    }

    #[test]
    fn resolve_two_flexible_columns_share_leftover_equally() {
        let widths = resolve_columns(&[GridItem::flexible(), GridItem::flexible()], 210.0, 10.0);
        // available = 210, spacing = 10, leftover = 200; each = 100.
        approx(widths[0], 100.0);
        approx(widths[1], 100.0);
    }

    #[test]
    fn resolve_flexible_clamps_to_max() {
        let widths = resolve_columns(
            &[GridItem::flexible_range(10.0, 50.0), GridItem::flexible()],
            300.0,
            0.0,
        );
        // First clamped to 50; second gets the rest = 250.
        approx(widths[0], 50.0);
        approx(widths[1], 250.0);
    }

    #[test]
    fn resolve_adaptive_packs_columns() {
        // 100-wide adaptive in a 350px box → 3 columns of 100 fit (300 + 0 spacing = 300 ≤ 350)
        let widths = resolve_columns(&[GridItem::adaptive(100.0)], 350.0, 0.0);
        assert_eq!(widths.len(), 3);
        approx(widths[0], 350.0 / 3.0);
        approx(widths[2], 350.0 / 3.0);
    }

    #[test]
    fn resolve_adaptive_with_spacing() {
        // 100-wide adaptive, spacing 10. (3 * 100) + (2 * 10) = 320 ≤ 350; 4 cols would need 430.
        let widths = resolve_columns(&[GridItem::adaptive(100.0)], 350.0, 10.0);
        assert_eq!(widths.len(), 3);
        // Total used: 3*w + 2*10 = available → 3*w = 330 → w = 110
        approx(widths[0], 110.0);
    }

    #[test]
    fn resolve_mix_fixed_and_adaptive() {
        // Fixed 50 + Adaptive(40) in 300px box. Non-adaptive min = 50; spacing = 0.
        // Budget for adaptive = 250. Cols of 40 that fit: floor(250/40) = 6.
        // 6 * 40 = 240, leftover 10 distributed → each 40 + 10/6.
        let widths = resolve_columns(
            &[GridItem::fixed(50.0), GridItem::adaptive(40.0)],
            300.0,
            0.0,
        );
        assert_eq!(widths.len(), 7); // 1 fixed + 6 adaptive
        approx(widths[0], 50.0);
    }

    #[test]
    fn resolve_empty_template_returns_empty() {
        assert!(resolve_columns(&[], 100.0, 0.0).is_empty());
    }

    #[test]
    fn lazy_vgrid_layout_two_columns_three_children() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = LazyVGrid::new(
            vec![GridItem::flexible(), GridItem::flexible()],
            (
                RectView::filled(Color::RED).size(50.0, 30.0),
                RectView::filled(Color::GREEN).size(50.0, 50.0),
                RectView::filled(Color::BLUE).size(50.0, 20.0),
            ),
        )
        .spacing(10.0);
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(220.0, 1000.0)),
            &mut layout_ctx,
        );

        // Two flexible cols sharing 220 - 10 = 210; each = 105.
        // Row 0 height = max(30, 50) = 50. Row 1 height = 20.
        // Total height = 50 + 10 + 20 = 80. Width = 220.
        approx(size.width, 220.0);
        approx(size.height, 80.0);
    }

    #[test]
    fn lazy_vgrid_layout_single_adaptive_column_packs_three_children() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = LazyVGrid::new(
            vec![GridItem::adaptive(60.0)],
            (
                RectView::filled(Color::RED).size(60.0, 30.0),
                RectView::filled(Color::GREEN).size(60.0, 30.0),
                RectView::filled(Color::BLUE).size(60.0, 30.0),
            ),
        );
        let mut element = view.build(&mut build_ctx);

        let _ = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(180.0, 1000.0)),
            &mut layout_ctx,
        );

        assert_eq!(element.cached_child_bounds().len(), 3);
        // All three on row 0 (3 columns of 60 fit in 180).
        let bounds = element.cached_child_bounds();
        approx(bounds[0].origin.y, 0.0);
        approx(bounds[1].origin.y, 0.0);
        approx(bounds[2].origin.y, 0.0);
    }

    #[test]
    fn lazy_vgrid_rebuild_swaps_column_template() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);

        let view = LazyVGrid::new(
            vec![GridItem::flexible()],
            (RectView::filled(Color::RED).size(50.0, 30.0),),
        );
        let mut element = view.build(&mut build_ctx);

        let new_view = LazyVGrid::new(
            vec![GridItem::flexible(), GridItem::flexible()],
            (RectView::filled(Color::RED).size(50.0, 30.0),),
        );
        let _ = new_view.rebuild(&mut element, &mut build_ctx);
        assert_eq!(element.columns.len(), 2);
        assert!(element.dirty.needs_layout);
    }
}
