//! CSS-like typed flex layout.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::lifecycle::ElementNode;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::component::view_tuple::ViewTuple;
use crate::interaction::ElementId;
use crate::layout::{
    AlignContent, AlignItems, Axis, BoxConstraints, FlexDirection, FlexItemStyle, FlexWrap,
    JustifyContent, Point, Rect, Size, SizeConstraint, Transform2D,
};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::responsive::{Responsive, StyleContext};

/// A flex container.
#[derive(Clone, Debug)]
pub struct Flex<C> {
    children: C,
    direction: FlexDirection,
    wrap: FlexWrap,
    justify_content: JustifyContent,
    align_items: AlignItems,
    align_content: AlignContent,
    gap: f32,
}

impl<C: ViewTuple> Flex<C> {
    /// Create a row flex container.
    #[inline]
    pub fn row(children: C) -> Self {
        Self::new(children).direction(FlexDirection::Row)
    }

    /// Create a column flex container.
    #[inline]
    pub fn column(children: C) -> Self {
        Self::new(children).direction(FlexDirection::Column)
    }

    /// Create a flex container.
    #[inline]
    pub fn new(children: C) -> Self {
        Self {
            children,
            direction: FlexDirection::Row,
            wrap: FlexWrap::NoWrap,
            justify_content: JustifyContent::Start,
            align_items: AlignItems::Start,
            align_content: AlignContent::Start,
            gap: 0.0,
        }
    }

    /// Set main-axis direction.
    #[inline]
    #[must_use]
    pub const fn direction(mut self, direction: FlexDirection) -> Self {
        self.direction = direction;
        self
    }

    /// Set wrapping behavior.
    #[inline]
    #[must_use]
    pub const fn wrap(mut self, wrap: FlexWrap) -> Self {
        self.wrap = wrap;
        self
    }

    /// Set main-axis distribution.
    #[inline]
    #[must_use]
    pub const fn justify_content(mut self, justify_content: JustifyContent) -> Self {
        self.justify_content = justify_content;
        self
    }

    /// Set cross-axis item alignment.
    #[inline]
    #[must_use]
    pub const fn align_items(mut self, align_items: AlignItems) -> Self {
        self.align_items = align_items;
        self
    }

    /// Set cross-axis line distribution for wrapped flex layouts.
    #[inline]
    #[must_use]
    pub const fn align_content(mut self, align_content: AlignContent) -> Self {
        self.align_content = align_content;
        self
    }

    /// Set gap between children.
    #[inline]
    #[must_use]
    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap.max(0.0);
        self
    }

    /// Alias for [`Self::gap`] for consistency with stack containers.
    #[inline]
    #[must_use]
    pub fn spacing(self, spacing: f32) -> Self {
        self.gap(spacing)
    }
}

impl<C: ViewTuple> View for Flex<C> {
    type Element = FlexElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        FlexElement::new(self.layout(), self.children.build_all(ctx))
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Container delegation (audit G1 step 3): same lift as the stacks —
    /// own replace/reorder escalates, otherwise the merged child outcome
    /// decides (a deep StructureChanged propagates; a content tick stays
    /// content).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let layout_changed = element.update_layout(self.layout());
        let result = self.children.rebuild_all_retaining(
            &mut element.children,
            &element.child_positions,
            &mut element.retained,
            ctx,
        );
        if result.changed || result.any_replaced {
            element.invalidate_layout();
        }
        element.dirty.clear_rebuild();
        if result.any_replaced || result.reordered {
            RebuildOutcome::StructureChanged
        } else if layout_changed || result.changed {
            RebuildOutcome::ContentChanged.merge(result.outcome)
        } else {
            RebuildOutcome::NoChange
        }
    }
}

impl<C> Flex<C> {
    #[inline]
    const fn layout(&self) -> FlexLayout {
        FlexLayout {
            direction: self.direction,
            wrap: self.wrap,
            justify_content: self.justify_content,
            align_items: self.align_items,
            align_content: self.align_content,
            gap: self.gap,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct FlexLayout {
    direction: FlexDirection,
    wrap: FlexWrap,
    justify_content: JustifyContent,
    align_items: AlignItems,
    align_content: AlignContent,
    gap: f32,
}

/// Element backing [`Flex`].
pub struct FlexElement {
    id: ElementId,
    layout: FlexLayout,
    children: Vec<ElementNode>,
    retained: RetainedRemovals,
    child_sizes: Vec<Size>,
    child_positions: Vec<Rect>,
    line_layouts: Vec<FlexLineLayout>,
    dirty: DirtyFlags,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct FlexLineLayout {
    start: usize,
    end: usize,
    main_size: f32,
    cross_size: f32,
}

impl FlexElement {
    fn new(layout: FlexLayout, children: Vec<ElementNode>) -> Self {
        let len = children.len();
        Self {
            id: ElementId::new(),
            layout,
            children,
            retained: RetainedRemovals::default(),
            child_sizes: Vec::with_capacity(len),
            child_positions: Vec::with_capacity(len),
            line_layouts: Vec::new(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn update_layout(&mut self, layout: FlexLayout) -> bool {
        if self.layout == layout {
            return false;
        }
        self.layout = layout;
        self.invalidate_layout();
        true
    }

    fn invalidate_layout(&mut self) {
        self.dirty.mark_layout();
    }

    fn direction_axis(&self) -> Axis {
        match self.layout.direction {
            FlexDirection::Row => Axis::Horizontal,
            FlexDirection::Column => Axis::Vertical,
        }
    }

    fn compute_layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let count = self.children.len();
        self.child_sizes.clear();
        self.child_sizes.resize(count, Size::ZERO);
        if count == 0 {
            self.line_layouts.clear();
            return constraints.constrain(Size::ZERO);
        }

        let axis = self.direction_axis();
        let width_constraint = axis_constraint(constraints.min.width, constraints.max.width);
        let height_constraint = axis_constraint(constraints.min.height, constraints.max.height);
        let (main_proposal, cross_proposal) = match self.layout.direction {
            FlexDirection::Row => (width_constraint, height_constraint),
            FlexDirection::Column => (height_constraint, width_constraint),
        };
        let available_main = main_proposal.max_value();
        let available_cross = cross_proposal.max_value();

        // layout-v2: only `AlignItems::Stretch` wants children to adopt the
        // container's cross size, so it keeps the tight (`Exact`) cross. Every
        // other alignment (`Start` / `Center` / `End`) must propose a LOOSE
        // cross during measurement so each child returns its natural cross size
        // (and is then aligned within the line). A tight cross would force the
        // child to the container cross — tripping the owner's
        // `constrain(returned) == returned` invariant for a smaller child, and
        // collapsing Center/End to Start. The dedicated stretch pass
        // (`apply_flex_cross_axis_stretch`) re-proposes a tight `Exact(line_cross)`.
        let child_cross_proposal = if matches!(self.layout.align_items, AlignItems::Stretch) {
            cross_proposal
        } else {
            loosen_constraint(cross_proposal)
        };

        let styles = self.collect_flex_item_styles(ctx, available_main, available_cross);
        let (base_mains, measured_mains) =
            self.measure_flex_base_mains(ctx, axis, available_main, child_cross_proposal, &styles);
        let ranges = flex_line_ranges(
            &base_mains,
            available_main,
            self.layout.gap,
            self.layout.wrap,
        );
        let final_mains = solve_flex_final_mains(
            &base_mains,
            &ranges,
            &styles,
            available_main,
            self.layout.gap,
            self.layout.direction,
        );
        self.measure_flex_final_pass(
            ctx,
            axis,
            child_cross_proposal,
            &final_mains,
            &ranges,
            &measured_mains,
        );

        let (container_main, container_cross, cross_total) = self.compute_flex_container_sizes(
            main_proposal,
            cross_proposal,
            available_main,
            &styles,
        );

        if matches!(self.layout.align_items, AlignItems::Stretch) && available_cross.is_some() {
            self.apply_flex_cross_axis_stretch(
                ctx,
                axis,
                container_cross,
                cross_total,
                &final_mains,
            );
        }

        axis.pack(container_main, container_cross)
    }

    /// Build a `StyleContext` whose container inline size matches the
    /// flex line about to be performed — matching CSS container query
    /// semantics — then collect each child's `FlexItemStyle` (defaulted
    /// when the child does not implement [`Element::flex_item_style`]).
    fn collect_flex_item_styles(
        &self,
        ctx: &LayoutCtx,
        available_main: Option<f32>,
        available_cross: Option<f32>,
    ) -> Vec<FlexItemStyle> {
        let proposed_main = available_main.unwrap_or(0.0);
        let proposed_cross = available_cross.unwrap_or(0.0);
        let proposed_size = match self.layout.direction {
            FlexDirection::Row => Size::new(proposed_main, proposed_cross),
            FlexDirection::Column => Size::new(proposed_cross, proposed_main),
        };
        let mut style_ctx = StyleContext::from_environment(ctx.environment());
        style_ctx.container = crate::responsive::ContainerMetrics::new(proposed_size);
        self.children
            .iter()
            .map(|child| child.flex_item_style(&style_ctx).unwrap_or_default())
            .collect()
    }

    /// Initial measurement pass: layout each child against its
    /// `flex-basis` (auto / px / percent), clamp the main-axis result
    /// to `[min, max]`, and seed `child_sizes` with the clamped main and
    /// measured cross. Returns `(base_mains, measured_mains)`: the
    /// clamped bases the solver works on, plus the main-axis extent each
    /// child actually RETURNED, which the final pass compares against the
    /// solved main to skip re-proposals the child already satisfies
    /// (audit H4).
    fn measure_flex_base_mains(
        &mut self,
        ctx: &mut LayoutCtx,
        axis: Axis,
        available_main: Option<f32>,
        cross_proposal: SizeConstraint,
        styles: &[FlexItemStyle],
    ) -> (Vec<f32>, Vec<f32>) {
        let count = self.children.len();
        let mut base_mains = vec![0.0; count];
        let mut measured_mains = vec![0.0; count];
        for index in 0..count {
            let style = styles[index];
            let basis = match style.basis {
                crate::layout::Length::Auto => None,
                crate::layout::Length::Px(value) => Some(value.max(0.0)),
                crate::layout::Length::Percent(percent) => {
                    available_main.map(|main| (main * percent).max(0.0))
                }
            };
            let child_constraints = constraints_for_axes(
                axis,
                basis.map_or(SizeConstraint::Unconstrained, SizeConstraint::Exact),
                cross_proposal,
            );
            let measured = ctx.layout_child(&mut self.children[index], child_constraints, true);
            let measured_main = axis.extract(measured);
            let main = clamp_main(
                basis.unwrap_or(measured_main),
                style.min_main(self.layout.direction),
                style.max_main(self.layout.direction),
            );
            base_mains[index] = main;
            measured_mains[index] = measured_main;
            self.child_sizes[index] = set_main_axis(axis, measured, main);
        }
        (base_mains, measured_mains)
    }

    /// Second measurement pass: re-layout each child against its solved
    /// main-axis size, record the per-line `FlexLineLayout`, and update
    /// `child_sizes` with the final main-axis value.
    ///
    /// Audit H4: the re-layout is SKIPPED for a child whose pass-1 layout
    /// already returned exactly `final_main` (the common auto-basis,
    /// no-grow/no-shrink case). The cross proposal is identical in both
    /// passes by construction, so the child is already laid at precisely
    /// the box pass 2 would propose — re-proposing `Exact(final_main)`
    /// only changed the cache key, evicting pass 1's `Unconstrained`
    /// entry and guaranteeing both passes miss on every later relayout
    /// (2× child layouts per flex relayout, 2^depth nested).
    fn measure_flex_final_pass(
        &mut self,
        ctx: &mut LayoutCtx,
        axis: Axis,
        cross_proposal: SizeConstraint,
        final_mains: &[f32],
        ranges: &[(usize, usize)],
        measured_mains: &[f32],
    ) {
        self.line_layouts.clear();
        for &(start, end) in ranges {
            let mut line_cross: f32 = 0.0;
            for (index, final_main) in final_mains
                .iter()
                .copied()
                .enumerate()
                .take(end)
                .skip(start)
            {
                let measured = if final_main == measured_mains[index] {
                    // Pass 1 already laid this child at exactly the solved
                    // main under the same cross proposal — reuse its size
                    // (`child_sizes` holds the measured cross; the main may
                    // have been seeded with the clamped base, so re-pin it).
                    set_main_axis(axis, self.child_sizes[index], final_main)
                } else {
                    let child_constraints = constraints_for_axes(
                        axis,
                        SizeConstraint::Exact(final_main),
                        cross_proposal,
                    );
                    ctx.layout_child(&mut self.children[index], child_constraints, true)
                };
                line_cross = line_cross.max(cross_axis_extract(axis, measured));
                self.child_sizes[index] = set_main_axis(axis, measured, final_main);
            }
            let line_gap_total = self.layout.gap * end.saturating_sub(start + 1) as f32;
            self.line_layouts.push(FlexLineLayout {
                start,
                end,
                main_size: final_mains[start..end].iter().sum::<f32>() + line_gap_total,
                cross_size: line_cross,
            });
        }
    }

    /// Resolve the flex container's outer size from the per-line
    /// layouts. Returns `(container_main, container_cross,
    /// cross_total)` — the third value is the raw cross-axis sum used
    /// by the optional stretch pass.
    fn compute_flex_container_sizes(
        &self,
        main_proposal: SizeConstraint,
        cross_proposal: SizeConstraint,
        available_main: Option<f32>,
        styles: &[FlexItemStyle],
    ) -> (f32, f32, f32) {
        let max_line_main = self
            .line_layouts
            .iter()
            .map(|line| line.main_size)
            .fold(0.0, f32::max);
        let grow_total: f32 = styles.iter().map(|style| style.grow).sum();
        let fill_main = grow_total > 0.0 && available_main.is_some();
        let container_main = if fill_main {
            available_main.unwrap_or(max_line_main)
        } else {
            main_proposal.resolve(max_line_main)
        };
        let line_gap_total = self.layout.gap * self.line_layouts.len().saturating_sub(1) as f32;
        let cross_total = self
            .line_layouts
            .iter()
            .map(|line| line.cross_size)
            .sum::<f32>()
            + line_gap_total;
        let container_cross = cross_proposal.resolve(cross_total);
        (container_main, container_cross, cross_total)
    }

    /// CSS `align-items: stretch` (with optional `align-content: stretch`
    /// for `flex-wrap: wrap`): grow each line's cross size to fill the
    /// container, then re-layout each child against the stretched line
    /// cross. `NoWrap` collapses every line to the container cross.
    fn apply_flex_cross_axis_stretch(
        &mut self,
        ctx: &mut LayoutCtx,
        axis: Axis,
        container_cross: f32,
        cross_total: f32,
        final_mains: &[f32],
    ) {
        let stretch_extra = if matches!(self.layout.align_content, AlignContent::Stretch)
            && matches!(self.layout.wrap, FlexWrap::Wrap)
        {
            (container_cross - cross_total).max(0.0)
        } else {
            0.0
        };
        let per_line_extra = if self.line_layouts.is_empty() {
            0.0
        } else {
            stretch_extra / self.line_layouts.len() as f32
        };

        for line in &mut self.line_layouts {
            let line_cross = if matches!(self.layout.wrap, FlexWrap::NoWrap) {
                container_cross
            } else {
                line.cross_size + per_line_extra
            };
            line.cross_size = line_cross;

            for (index, final_main) in final_mains
                .iter()
                .copied()
                .enumerate()
                .take(line.end)
                .skip(line.start)
            {
                // Audit H4 (same skip as `measure_flex_final_pass`): a child
                // already laid at exactly (final_main, line_cross) gains
                // nothing from the tight re-propose — re-laying it only
                // re-keys its cache slot and guarantees later misses.
                let target =
                    set_main_and_cross(axis, self.child_sizes[index], final_main, line_cross);
                if self.child_sizes[index] == target {
                    continue;
                }
                let child_constraints = constraints_for_axes(
                    axis,
                    SizeConstraint::Exact(final_main),
                    SizeConstraint::Exact(line_cross),
                );
                let measured = ctx.layout_child(&mut self.children[index], child_constraints, true);
                self.child_sizes[index] =
                    set_main_and_cross(axis, measured, final_main, line_cross);
            }
        }
    }

    /// Position each child into a LOCAL rect inside `bounds` (the resolved
    /// container box at the local origin). Folded out of the old
    /// `layout_children`: children were already laid out by `ctx.layout_child`
    /// during `compute_layout`, so this only records `child_positions`, read
    /// by render and hit-test.
    fn arrange_children(&mut self, bounds: Rect) {
        self.child_positions.clear();
        self.child_positions.resize(self.children.len(), Rect::ZERO);
        if self.children.is_empty() {
            return;
        }

        let axis = self.direction_axis();
        let bounds_main = axis.extract(bounds.size);
        let bounds_cross = cross_axis_extract(axis, bounds.size);
        let is_wrapping = matches!(self.layout.wrap, FlexWrap::Wrap);
        let line_gap_count = if is_wrapping {
            self.line_layouts.len().saturating_sub(1) as f32
        } else {
            0.0
        };
        let lines_cross_total = self
            .line_layouts
            .iter()
            .map(|line| {
                if is_wrapping {
                    line.cross_size
                } else {
                    bounds_cross
                }
            })
            .sum::<f32>()
            + self.layout.gap * line_gap_count;
        let cross_extra = (bounds_cross - lines_cross_total).max(0.0);
        let (mut line_cross_offset, line_gap) = cross_axis_offsets(
            self.layout.align_content,
            cross_extra,
            self.layout.gap,
            line_gap_count,
        );

        for line in &self.line_layouts {
            let line_cross = if is_wrapping {
                line.cross_size
            } else {
                bounds_cross
            };
            let item_gap_count = line.end.saturating_sub(line.start + 1) as f32;
            let line_main_total = self.child_sizes[line.start..line.end]
                .iter()
                .map(|size| axis.extract(*size))
                .sum::<f32>()
                + self.layout.gap * item_gap_count;
            let main_extra = (bounds_main - line_main_total).max(0.0);
            let (mut main_offset, item_gap) = main_axis_offsets(
                self.layout.justify_content,
                main_extra,
                self.layout.gap,
                item_gap_count,
            );

            for (index, child_size) in self
                .child_sizes
                .iter()
                .copied()
                .enumerate()
                .take(line.end)
                .skip(line.start)
            {
                let child_main = axis.extract(child_size);
                let child_cross = cross_axis_extract(axis, child_size);
                let item_cross_offset = match self.layout.align_items {
                    AlignItems::Start | AlignItems::Stretch => 0.0,
                    AlignItems::Center => (line_cross - child_cross).max(0.0) / 2.0,
                    AlignItems::End => (line_cross - child_cross).max(0.0),
                };
                let local = rect_for_axes(
                    axis,
                    main_offset,
                    line_cross_offset + item_cross_offset,
                    child_main,
                    child_cross,
                );
                self.child_positions[index] = local;
                main_offset += child_main + item_gap;
            }

            line_cross_offset += line_cross + line_gap;
        }
    }
}

/// Grow / shrink each flex line's main-axis sizes toward
/// `available_main`. Pure function: clones `base_mains` once and
/// applies per-line `distribute_growth` / `distribute_shrink` in place.
fn solve_flex_final_mains(
    base_mains: &[f32],
    ranges: &[(usize, usize)],
    styles: &[FlexItemStyle],
    available_main: Option<f32>,
    gap: f32,
    direction: FlexDirection,
) -> Vec<f32> {
    let mut final_mains = base_mains.to_vec();
    for &(start, end) in ranges {
        let line_gap_total = gap * end.saturating_sub(start + 1) as f32;
        let base_total = base_mains[start..end].iter().sum::<f32>() + line_gap_total;
        let Some(available) = available_main else {
            continue;
        };
        let free_space = available - base_total;
        if free_space > 0.0 && styles[start..end].iter().any(|style| style.grow > 0.0) {
            distribute_growth(
                &mut final_mains[start..end],
                &styles[start..end],
                direction,
                free_space,
            );
        } else if free_space < 0.0 {
            distribute_shrink(
                &mut final_mains[start..end],
                &styles[start..end],
                direction,
                -free_space,
            );
        }
    }
    final_mains
}

impl Element for FlexElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Only build a `LifecycleContext` (which clones/constructs a
        // `RuntimeContext`) when there is actually something to prune. The
        // common path — no children mid exit-transition — skips it entirely,
        // keeping steady-state layout allocation-free (audit H8; same gate
        // as `StackElement::layout`).
        if !self.retained.is_empty() {
            self.retained.prune_completed(&ctx.lifecycle_context());
        }
        // Pass the incoming box constraints straight into the multi-pass flex
        // algorithm; it recovers the per-axis `SizeConstraint` reasoning it
        // needs internally via `axis_constraint`.
        let size = self.compute_layout(constraints, ctx);
        self.dirty.needs_layout = false;
        // Single pass: arrange children into local rects against the resolved
        // size. `ctx.layout_child` already laid each child's subtree out, so
        // arrangement only records the local positions (read by render/hit-test).
        let own = constraints.constrain(size);
        self.arrange_children(Rect::new(Point::ZERO, own));
        own
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        self.retained.render(ctx);
        for (child, child_bounds) in self.children.iter().zip(&self.child_positions) {
            ctx.push_transform(Transform2D::from_translation(child_bounds.origin));
            child.render_culled(ctx, child_bounds.size);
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
        &self.child_positions
    }

    fn set_child_bound(&mut self, index: usize, bounds: Rect) {
        if index < self.child_positions.len() {
            self.child_positions[index] = bounds;
        }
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

/// Wrapper that makes a child participate in flex layout.
#[derive(Clone, Debug)]
pub struct FlexItem<V> {
    child: V,
    style: FlexItemStyle,
}

impl<V> FlexItem<V> {
    /// Wrap a child with flex item metadata.
    #[inline]
    pub const fn new(child: V, style: FlexItemStyle) -> Self {
        Self { child, style }
    }
}

impl<V: View> View for FlexItem<V> {
    type Element = FlexItemElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        FlexItemElement {
            id: ElementId::new(),
            child: self.child.build_any(ctx),
            style: self.style,
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 residual): own style updates are
    /// content-level; the child's outcome passes through so a deep
    /// structural change reaches the root while a per-tick content
    /// rewrite under a flex child keeps the ADR-021 topology caches
    /// hot. A child TYPE switch replaces the element — structural.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let style_changed = element.style != self.style;
        element.style = self.style;
        let child_outcome = Reconciler::reconcile_child_outcome(
            &self.child,
            &mut element.child,
            element.child_bounds,
            &mut element.retained,
            ctx,
        );
        let own = if style_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        let outcome = own.merge(child_outcome);
        if outcome.any_change() {
            element.dirty.mark_layout();
        }
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`FlexItem`].
pub struct FlexItemElement {
    id: ElementId,
    child: ElementNode,
    style: FlexItemStyle,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for FlexItemElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: child fills this element at the local origin.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, child_size);
        constraints.constrain(child_size)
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

    fn flex_item_style(&self, ctx: &StyleContext) -> Option<FlexItemStyle> {
        let constraints = self.child.flex_item_style(ctx).unwrap_or_default();
        Some(self.style.with_constraints_from(constraints))
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

/// Wrapper that participates in flex layout with a responsive style.
///
/// Mirrors [`FlexItem`], but the [`FlexItemStyle`] is resolved at layout time
/// against the nearest `ResponsiveContainer`, the same way
/// [`ResponsiveFrame`](crate::component::layout::ResponsiveFrame) and
/// [`ResponsivePadding`](crate::component::layout::ResponsivePadding) resolve
/// their values. This is the kui equivalent of CSS container queries applied
/// to flex properties: a single subtree with style values that change as the
/// container resizes — no tree-switching, no dual-mounted branches.
#[derive(Clone, Debug)]
pub struct ResponsiveFlexItem<V> {
    child: V,
    spec: Responsive<FlexItemStyle>,
}

impl<V> ResponsiveFlexItem<V> {
    /// Wrap a child with a responsive flex item style.
    #[inline]
    pub const fn new(child: V, spec: Responsive<FlexItemStyle>) -> Self {
        Self { child, spec }
    }
}

impl<V: View> View for ResponsiveFlexItem<V> {
    type Element = ResponsiveFlexItemElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ResponsiveFlexItemElement {
            id: ElementId::new(),
            child: self.child.build_any(ctx),
            spec: self.spec.clone(),
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 residual): same lift as
    /// [`FlexItem`] — own spec updates are content-level, the child's
    /// outcome passes through, and only a child TYPE switch reports
    /// structure.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let spec_changed = element.spec != self.spec;
        element.spec = self.spec.clone();
        let child_outcome = Reconciler::reconcile_child_outcome(
            &self.child,
            &mut element.child,
            element.child_bounds,
            &mut element.retained,
            ctx,
        );
        let own = if spec_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        let outcome = own.merge(child_outcome);
        if outcome.any_change() {
            element.dirty.mark_layout();
        }
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`ResponsiveFlexItem`].
pub struct ResponsiveFlexItemElement {
    id: ElementId,
    child: ElementNode,
    spec: Responsive<FlexItemStyle>,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for ResponsiveFlexItemElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: child fills this element at the local origin.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, child_size);
        constraints.constrain(child_size)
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

    fn flex_item_style(&self, ctx: &StyleContext) -> Option<FlexItemStyle> {
        let resolved = *self.spec.resolve(ctx);
        let constraints = self.child.flex_item_style(ctx).unwrap_or_default();
        Some(resolved.with_constraints_from(constraints))
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

/// Build child [`BoxConstraints`] from per-axis main/cross [`SizeConstraint`]s,
/// mapping them onto width/height according to the flex direction. Inverse of
/// the [`BoxConstraints::from_proposed`] bridge the child measurement used
/// before: `Exact(v)` pins both bounds, `AtMost(v)` is loose `[0, v]`, and
/// `Unconstrained` is unbounded `[0, ∞]`.
fn constraints_for_axes(
    axis: Axis,
    main_constraint: SizeConstraint,
    cross_constraint: SizeConstraint,
) -> BoxConstraints {
    let lo = |c: SizeConstraint| match c {
        SizeConstraint::Exact(v) => v,
        _ => 0.0,
    };
    let hi = |c: SizeConstraint| match c {
        SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
        SizeConstraint::Unconstrained => f32::INFINITY,
    };
    let (wc, hc) = match axis {
        Axis::Horizontal => (main_constraint, cross_constraint),
        Axis::Vertical => (cross_constraint, main_constraint),
    };
    BoxConstraints::new(Size::new(lo(wc), lo(hc)), Size::new(hi(wc), hi(hc)))
}

/// Loosen a constraint for a non-stretch flex item: a tight `Exact(v)`
/// becomes a loose `AtMost(v)` so the child returns its natural cross size
/// (to be aligned within the line). `AtMost` / `Unconstrained` pass through.
#[inline]
fn loosen_constraint(c: SizeConstraint) -> SizeConstraint {
    match c {
        SizeConstraint::Exact(v) => SizeConstraint::AtMost(v),
        other => other,
    }
}

/// Recover the legacy per-axis [`SizeConstraint`] from a `[min, max]` box axis,
/// so the flex algorithm keeps its `SizeConstraint`-based reasoning: tight →
/// `Exact(max)`, bounded-but-loose → `AtMost(max)`, unbounded → `Unconstrained`.
fn axis_constraint(min: f32, max: f32) -> SizeConstraint {
    if !max.is_finite() {
        SizeConstraint::Unconstrained
    } else if (max - min).abs() < 0.001 {
        SizeConstraint::Exact(max)
    } else {
        SizeConstraint::AtMost(max)
    }
}

fn cross_axis_extract(axis: Axis, size: Size) -> f32 {
    match axis {
        Axis::Horizontal => size.height,
        Axis::Vertical => size.width,
    }
}

fn set_main_axis(axis: Axis, size: Size, main: f32) -> Size {
    match axis {
        Axis::Horizontal => Size::new(main, size.height),
        Axis::Vertical => Size::new(size.width, main),
    }
}

fn set_main_and_cross(axis: Axis, size: Size, main: f32, cross: f32) -> Size {
    let _ = size;
    match axis {
        Axis::Horizontal => Size::new(main, cross),
        Axis::Vertical => Size::new(cross, main),
    }
}

fn rect_for_axes(axis: Axis, main: f32, cross: f32, main_size: f32, cross_size: f32) -> Rect {
    match axis {
        Axis::Horizontal => Rect::from_xywh(main, cross, main_size, cross_size),
        Axis::Vertical => Rect::from_xywh(cross, main, cross_size, main_size),
    }
}

fn clamp_main(value: f32, min: Option<f32>, max: Option<f32>) -> f32 {
    let min = min.unwrap_or(0.0);
    let max = max.unwrap_or(f32::INFINITY);
    value.clamp(min, max)
}

fn flex_line_ranges(
    base_mains: &[f32],
    available_main: Option<f32>,
    gap: f32,
    wrap: FlexWrap,
) -> Vec<(usize, usize)> {
    if base_mains.is_empty() {
        return Vec::new();
    }
    if matches!(wrap, FlexWrap::NoWrap) || available_main.is_none() {
        return vec![(0, base_mains.len())];
    }

    let available = available_main.unwrap_or(f32::INFINITY);
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut line_main = 0.0;
    for (index, main) in base_mains.iter().copied().enumerate() {
        let next_main = if index == start {
            main
        } else {
            line_main + gap + main
        };
        if index > start && next_main > available {
            ranges.push((start, index));
            start = index;
            line_main = main;
        } else {
            line_main = next_main;
        }
    }
    ranges.push((start, base_mains.len()));
    ranges
}

pub(super) fn distribute_growth(
    mains: &mut [f32],
    styles: &[FlexItemStyle],
    direction: FlexDirection,
    free_space: f32,
) {
    let mut remaining = free_space;
    let mut active: Vec<usize> = styles
        .iter()
        .enumerate()
        .filter_map(|(index, style)| (style.grow > 0.0).then_some(index))
        .collect();

    while remaining > 0.001 && !active.is_empty() {
        let grow_total: f32 = active.iter().map(|index| styles[*index].grow).sum();
        if grow_total <= 0.0 {
            break;
        }
        let mut consumed = 0.0;
        active.retain(|index| {
            let style = styles[*index];
            let share = remaining * style.grow / grow_total;
            let max = style.max_main(direction).unwrap_or(f32::INFINITY);
            let next = (mains[*index] + share).min(max);
            consumed += next - mains[*index];
            mains[*index] = next;
            mains[*index] < max - 0.001
        });
        if consumed <= 0.001 {
            break;
        }
        remaining -= consumed;
    }
}

pub(super) fn distribute_shrink(
    mains: &mut [f32],
    styles: &[FlexItemStyle],
    direction: FlexDirection,
    overflow: f32,
) {
    let mut remaining = overflow;
    let mut active: Vec<usize> = styles
        .iter()
        .enumerate()
        .filter_map(|(index, style)| (style.shrink > 0.0 && mains[index] > 0.0).then_some(index))
        .collect();

    while remaining > 0.001 && !active.is_empty() {
        let shrink_total: f32 = active
            .iter()
            .map(|index| styles[*index].shrink * mains[*index])
            .sum();
        if shrink_total <= 0.0 {
            break;
        }
        let mut consumed = 0.0;
        active.retain(|index| {
            let style = styles[*index];
            let weight = style.shrink * mains[*index];
            let share = remaining * weight / shrink_total;
            let min = style.min_main(direction).unwrap_or(0.0);
            let next = (mains[*index] - share).max(min);
            consumed += mains[*index] - next;
            mains[*index] = next;
            mains[*index] > min + 0.001
        });
        if consumed <= 0.001 {
            break;
        }
        remaining -= consumed;
    }
}

fn main_axis_offsets(
    justify: JustifyContent,
    extra: f32,
    base_gap: f32,
    gap_count: f32,
) -> (f32, f32) {
    match justify {
        JustifyContent::Start => (0.0, base_gap),
        JustifyContent::Center => (extra / 2.0, base_gap),
        JustifyContent::End => (extra, base_gap),
        JustifyContent::SpaceBetween if gap_count > 0.0 => (0.0, base_gap + extra / gap_count),
        JustifyContent::SpaceAround if gap_count >= 0.0 => {
            let slots = gap_count + 1.0;
            let around = extra / slots;
            (around / 2.0, base_gap + around)
        }
        JustifyContent::SpaceEvenly if gap_count >= 0.0 => {
            let slots = gap_count + 2.0;
            let even = extra / slots;
            (even, base_gap + even)
        }
        _ => (0.0, base_gap),
    }
}

fn cross_axis_offsets(
    align_content: AlignContent,
    extra: f32,
    base_gap: f32,
    gap_count: f32,
) -> (f32, f32) {
    match align_content {
        AlignContent::Start | AlignContent::Stretch => (0.0, base_gap),
        AlignContent::Center => (extra / 2.0, base_gap),
        AlignContent::End => (extra, base_gap),
        AlignContent::SpaceBetween if gap_count > 0.0 => (0.0, base_gap + extra / gap_count),
        AlignContent::SpaceAround if gap_count >= 0.0 => {
            let slots = gap_count + 1.0;
            let around = extra / slots;
            (around / 2.0, base_gap + around)
        }
        _ => (0.0, base_gap),
    }
}

impl Lifecycle for FlexElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl Lifecycle for FlexItemElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }
}

impl Lifecycle for ResponsiveFlexItemElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }
}

impl EventHandler for FlexElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let is_mouse_moved = matches!(event, InputEvent::MouseMoved { .. });
        let local_pos = match event {
            InputEvent::MouseMoved { x, y, .. } | InputEvent::MouseButton { x, y, .. } => {
                Some(Point::new(*x - bounds.origin.x, *y - bounds.origin.y))
            }
            _ => None,
        };

        let mut outcome = EventOutcome::ignored();
        for (child, local_bounds) in self
            .children
            .iter_mut()
            .zip(self.child_positions.iter())
            .rev()
        {
            if !is_mouse_moved && local_pos.is_some_and(|position| !local_bounds.contains(position))
            {
                continue;
            }
            let absolute_bounds = Rect::from_xywh(
                bounds.origin.x + local_bounds.origin.x,
                bounds.origin.y + local_bounds.origin.y,
                local_bounds.size.width,
                local_bounds.size.height,
            );
            outcome = outcome.or(child.on_event(event, ctx, absolute_bounds));
            if matches!(
                outcome.disposition,
                crate::component::EventDisposition::StopPropagation
            ) {
                return outcome;
            }
        }
        outcome
    }
}

impl EventHandler for FlexItemElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl EventHandler for ResponsiveFlexItemElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{LayoutModifiers, RectView};
    use crate::environment::Environment;
    use crate::layout::{LayoutOwner, Length};
    use crate::style::Color;

    fn layout_view<V: View>(view: V, constraints: BoxConstraints) -> V::Element {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        // layout-v2: single-pass layout measures and arranges children in one
        // pass; child positions are read back via `cached_child_bounds`.
        let _ = Element::layout(&mut element, constraints, &mut layout_ctx);
        element
    }

    fn rect() -> impl View {
        RectView::new().fill(Color::WHITE).frame_height(10.0)
    }

    #[test]
    fn equal_flex_children_split_width_into_thirds() {
        let element = layout_view(
            Flex::row((
                rect().flex(1.0, 1.0, Length::Px(0.0)),
                rect().flex(1.0, 1.0, Length::Px(0.0)),
                rect().flex(1.0, 1.0, Length::Px(0.0)),
            ))
            .align_items(AlignItems::Stretch),
            BoxConstraints::tight(Size::new(900.0, 30.0)),
        );
        let bounds = Element::cached_child_bounds(&element);

        assert_eq!(bounds.len(), 3);
        assert!((bounds[0].width() - 300.0).abs() < 0.01);
        assert!((bounds[1].left() - 300.0).abs() < 0.01);
        assert!((bounds[2].left() - 600.0).abs() < 0.01);
    }

    #[test]
    fn no_wrap_row_centers_items_against_container_cross_size() {
        let element = layout_view(
            Flex::row((RectView::new().fill(Color::WHITE).frame_size(20.0, 10.0),))
                .align_items(AlignItems::Center),
            BoxConstraints::tight(Size::new(120.0, 44.0)),
        );
        let bounds = Element::cached_child_bounds(&element);

        assert_eq!(bounds.len(), 1);
        assert!((bounds[0].top() - 17.0).abs() < 0.01);
        assert!((bounds[0].height() - 10.0).abs() < 0.01);
    }

    #[test]
    fn flex_growth_respects_max_width_constraints() {
        let element = layout_view(
            Flex::row((
                rect().flex(1.0, 1.0, Length::Px(0.0)).max_width(100.0),
                rect().flex(1.0, 1.0, Length::Px(0.0)),
            )),
            BoxConstraints::tight(Size::new(300.0, 20.0)),
        );
        let bounds = Element::cached_child_bounds(&element);

        assert!((bounds[0].width() - 100.0).abs() < 0.01);
        assert!((bounds[1].width() - 200.0).abs() < 0.01);
    }

    #[test]
    fn flex_shrink_respects_min_width_constraints() {
        let element = layout_view(
            Flex::row((
                RectView::new()
                    .fill(Color::WHITE)
                    .frame_width(200.0)
                    .flex(0.0, 1.0, Length::Px(200.0))
                    .min_width(150.0),
                RectView::new().fill(Color::WHITE).frame_width(200.0).flex(
                    0.0,
                    1.0,
                    Length::Px(200.0),
                ),
            )),
            BoxConstraints::tight(Size::new(300.0, 20.0)),
        );
        let bounds = Element::cached_child_bounds(&element);

        assert!((bounds[0].width() - 150.0).abs() < 0.01);
        assert!((bounds[1].width() - 150.0).abs() < 0.01);
    }

    // -----------------------------------------------------------------------
    // Audit H4: the two-pass flex layout must not thrash the owner's
    // (constraints → size) cache. Pass 1 proposes `Unconstrained` main for
    // auto-basis children; pass 2 used to unconditionally re-propose
    // `Exact(final_main)` — a guaranteed cache miss whose result the child
    // already had, and whose record evicted pass 1's entry so the NEXT
    // relayout missed pass 1 too (2× child layouts per flex relayout,
    // compounding 2^depth for nested flexes).
    // -----------------------------------------------------------------------

    /// Leaf that counts how many times its `Element::layout` actually runs
    /// (owner cache hits do not reach the element).
    struct CountingLeaf {
        natural: Size,
        id: ElementId,
        calls: std::sync::Arc<std::sync::atomic::AtomicU32>,
        style: Option<FlexItemStyle>,
    }

    impl Element for CountingLeaf {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            constraints.constrain(self.natural)
        }
        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}
        fn flex_item_style(&self, _ctx: &StyleContext) -> Option<FlexItemStyle> {
            self.style
        }
        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    type LayoutCalls = std::sync::Arc<std::sync::atomic::AtomicU32>;

    fn counting_leaf(natural: Size, style: Option<FlexItemStyle>) -> (ElementNode, LayoutCalls) {
        let calls: LayoutCalls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let node = ElementNode::new(CountingLeaf {
            natural,
            id: ElementId::new(),
            calls: calls.clone(),
            style,
        });
        (node, calls)
    }

    fn row_layout() -> FlexLayout {
        FlexLayout {
            direction: FlexDirection::Row,
            wrap: FlexWrap::NoWrap,
            justify_content: JustifyContent::Start,
            align_items: AlignItems::Start,
            align_content: AlignContent::Start,
            gap: 0.0,
        }
    }

    #[test]
    fn auto_basis_flex_lays_each_unchanged_child_once() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut counters = Vec::new();
        let children: Vec<ElementNode> = (0..4)
            .map(|_| {
                let (node, calls) = counting_leaf(Size::new(40.0, 10.0), None);
                counters.push(calls);
                node
            })
            .collect();
        let mut flex = FlexElement::new(row_layout(), children);

        // First layout: with `flex: 0 1 auto` and free space, the solved
        // main equals the measured natural main, so the final pass has
        // nothing to re-propose — each child must be laid exactly ONCE.
        let constraints = BoxConstraints::loose(Size::new(400.0, 100.0));
        Element::layout(&mut flex, constraints, &mut ctx);
        for (i, calls) in counters.iter().enumerate() {
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "child {i} must be laid exactly once on first layout",
            );
        }

        // Steady-state recompute under identical constraints: every child
        // is clean and its pass-1 constraints are in the owner cache —
        // zero additional element layouts.
        Element::layout(&mut flex, constraints, &mut ctx);
        for (i, calls) in counters.iter().enumerate() {
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "child {i} must not be re-laid on a steady-state flex recompute",
            );
        }
    }

    #[test]
    fn grown_flex_steady_state_relayout_adds_no_child_layouts() {
        // Growth scene (the audit's "real scenes still thrash" probe): two
        // `flex-grow: 1` auto-basis children genuinely need both passes on
        // the FIRST layout (natural measure, then the grown re-propose).
        // A steady-state recompute must hit the owner cache for BOTH pass
        // constraints — pass 1's `Unconstrained` and pass 2's
        // `Exact(grown)` — instead of re-laying every grown child twice
        // per relayout.
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let grow_style = FlexItemStyle {
            grow: 1.0,
            ..FlexItemStyle::DEFAULT
        };
        let mut counters = Vec::new();
        let children: Vec<ElementNode> = (0..2)
            .map(|_| {
                let (node, calls) = counting_leaf(Size::new(40.0, 10.0), Some(grow_style));
                counters.push(calls);
                node
            })
            .collect();
        let mut flex = FlexElement::new(row_layout(), children);

        let constraints = BoxConstraints::loose(Size::new(400.0, 100.0));
        Element::layout(&mut flex, constraints, &mut ctx);
        for (i, calls) in counters.iter().enumerate() {
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                2,
                "grown child {i} needs both real passes on first layout",
            );
        }
        // Children must actually have grown to half the container each.
        assert!((flex.child_sizes[0].width - 200.0).abs() < 0.01);
        assert!((flex.child_sizes[1].width - 200.0).abs() < 0.01);

        Element::layout(&mut flex, constraints, &mut ctx);
        for (i, calls) in counters.iter().enumerate() {
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                2,
                "grown child {i} must not be re-laid on a steady-state flex recompute",
            );
        }
    }

    /// Audit H8: the common steady-state layout path — no children mid
    /// exit-transition — must not construct a `LifecycleContext` (which
    /// clones/constructs a `RuntimeContext`) just to prune an empty
    /// retained set. Asserted RELATIVELY via the thread-local alloc
    /// counters: a layout with nothing retained must allocate strictly
    /// less than the identical layout with a mid-transition entry, whose
    /// prune branch legitimately pays the `LifecycleContext`.
    #[test]
    fn steady_state_flex_layout_skips_lifecycle_context_when_nothing_retained() {
        use crate::alloc_counter::thread_snapshot;

        /// Leaf that opts into removal transitions and never completes,
        /// keeping the retained set non-empty across layouts.
        struct ExitingLeaf {
            id: ElementId,
        }
        impl Element for ExitingLeaf {
            fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
                constraints.constrain(Size::new(10.0, 10.0))
            }
            fn render(&self, _ctx: &mut RenderContext, _size: Size) {}
            fn element_id(&self) -> ElementId {
                self.id
            }
            fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
                Some(self)
            }
            fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
                Some(self)
            }
        }
        impl Lifecycle for ExitingLeaf {
            fn begin_removal_transition(
                &mut self,
                _transaction: crate::animation::Transaction,
                _ctx: &LifecycleContext,
            ) -> bool {
                true
            }
            fn removal_transition_complete(&self, _ctx: &LifecycleContext) -> bool {
                false
            }
        }

        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let children: Vec<ElementNode> = (0..2)
            .map(|_| counting_leaf(Size::new(40.0, 10.0), None).0)
            .collect();
        let mut flex = FlexElement::new(row_layout(), children);
        let constraints = BoxConstraints::loose(Size::new(400.0, 100.0));

        // Warm caches, Vec capacities, and the shared test runtime.
        Element::layout(&mut flex, constraints, &mut ctx);
        Element::layout(&mut flex, constraints, &mut ctx);
        drop(ctx.lifecycle_context());

        let before = thread_snapshot();
        Element::layout(&mut flex, constraints, &mut ctx);
        let d_empty = thread_snapshot().delta_since(before);

        // Precondition for the guard to bite: constructing a
        // LifecycleContext in this fixture allocates (RuntimeContext::new
        // builds a CancellationToken, TaskGroup, and an Arc counter). If
        // this ever becomes alloc-free the relative assertion below goes
        // vacuous and needs a new probe.
        let before = thread_snapshot();
        drop(ctx.lifecycle_context());
        let lifecycle_cost = thread_snapshot().delta_since(before);
        assert!(
            lifecycle_cost.allocs >= 1,
            "fixture LifecycleContext construction must allocate; got {lifecycle_cost:?}",
        );

        // Retain a never-completing exit: the prune branch must now run
        // (and pay the LifecycleContext) on every layout.
        let lifecycle = ctx.lifecycle_context();
        let retained_ok = flex.retained.retain_or_unmount(
            ElementNode::new(ExitingLeaf {
                id: ElementId::new(),
            }),
            Rect::ZERO,
            crate::animation::Transaction::default(),
            &lifecycle,
        );
        assert!(retained_ok, "ExitingLeaf must be retained, not unmounted");
        Element::layout(&mut flex, constraints, &mut ctx); // warm retained path

        let before = thread_snapshot();
        Element::layout(&mut flex, constraints, &mut ctx);
        let d_retained = thread_snapshot().delta_since(before);

        assert!(
            d_empty.allocs < d_retained.allocs,
            "a steady-state flex layout with nothing retained must skip the \
             LifecycleContext construction: empty-retained layout allocated \
             {} times, retained layout {} times",
            d_empty.allocs,
            d_retained.allocs,
        );
    }

    #[test]
    fn flex_wrap_places_overflow_items_on_new_lines() {
        let element = layout_view(
            Flex::row((
                rect().frame_width(80.0),
                rect().frame_width(80.0),
                rect().frame_width(80.0),
            ))
            .wrap(FlexWrap::Wrap),
            BoxConstraints::loose(Size::new(160.0, 100.0)),
        );
        let bounds = Element::cached_child_bounds(&element);

        assert_eq!(bounds.len(), 3);
        assert!((bounds[0].left() - 0.0).abs() < 0.01);
        assert!((bounds[0].top() - 0.0).abs() < 0.01);
        assert!((bounds[1].left() - 80.0).abs() < 0.01);
        assert!((bounds[1].top() - 0.0).abs() < 0.01);
        assert!((bounds[2].left() - 0.0).abs() < 0.01);
        assert!((bounds[2].top() - 10.0).abs() < 0.01);
    }

    #[test]
    fn vec_boxed_flex_children_split_width_like_unboxed() {
        // The `Vec<Box<dyn AnyView>>` children path (what HStack/Flex use for
        // dynamic child lists) must still honor per-child `.flex(...)`. Mirrors
        // `equal_flex_children_split_width_into_thirds` with each child boxed.
        let element = layout_view(
            Flex::row(vec![
                Box::new(rect().flex(1.0, 1.0, Length::Px(0.0))) as Box<dyn AnyView>,
                Box::new(rect().flex(1.0, 1.0, Length::Px(0.0))) as Box<dyn AnyView>,
                Box::new(rect().flex(1.0, 1.0, Length::Px(0.0))) as Box<dyn AnyView>,
            ])
            .align_items(AlignItems::Stretch),
            BoxConstraints::tight(Size::new(900.0, 30.0)),
        );
        let bounds = Element::cached_child_bounds(&element);

        assert_eq!(bounds.len(), 3);
        assert!(
            (bounds[0].width() - 300.0).abs() < 0.01,
            "vec-boxed flex child 0 width = {} (want 300)",
            bounds[0].width()
        );
        assert!((bounds[1].width() - 300.0).abs() < 0.01);
        assert!((bounds[2].width() - 300.0).abs() < 0.01);
        assert!((bounds[1].left() - 300.0).abs() < 0.01);
        assert!((bounds[2].left() - 600.0).abs() < 0.01);
    }

    #[test]
    fn dynview_flex_child_grows() {
        // `DynView::new(...)` (the explicit Box<dyn AnyView>→View adapter) must
        // also forward `flex_item_style()` so a wrapped flex child grows. If
        // DynViewElement drops the flex style, the child collapses to width 0.
        use crate::component::data::DynView;
        let element = layout_view(
            Flex::row((
                DynView::new(Box::new(rect().flex(1.0, 1.0, Length::Px(0.0))) as Box<dyn AnyView>),
                DynView::new(Box::new(rect().flex(1.0, 1.0, Length::Px(0.0))) as Box<dyn AnyView>),
                DynView::new(Box::new(rect().flex(1.0, 1.0, Length::Px(0.0))) as Box<dyn AnyView>),
            ))
            .align_items(AlignItems::Stretch),
            BoxConstraints::tight(Size::new(900.0, 30.0)),
        );
        let bounds = Element::cached_child_bounds(&element);

        assert_eq!(bounds.len(), 3);
        assert!(
            (bounds[0].width() - 300.0).abs() < 0.01,
            "DynView flex child 0 width = {} (want 300)",
            bounds[0].width()
        );
        assert!((bounds[1].width() - 300.0).abs() < 0.01);
        assert!((bounds[2].width() - 300.0).abs() < 0.01);
    }

    #[test]
    fn accessibility_labeled_flex_child_grows() {
        // `.accessibility_label(...)` is a layout passthrough — it must forward
        // flex_item_style so a labeled flex child still grows. If the wrapper
        // drops the flex style, the child collapses to its (zero) base width.
        use crate::component::InteractionModifiers;
        let element = layout_view(
            Flex::row((
                rect()
                    .flex(1.0, 1.0, Length::Px(0.0))
                    .accessibility_label("a"),
                rect()
                    .flex(1.0, 1.0, Length::Px(0.0))
                    .accessibility_label("b"),
                rect()
                    .flex(1.0, 1.0, Length::Px(0.0))
                    .accessibility_label("c"),
            ))
            .align_items(AlignItems::Stretch),
            BoxConstraints::tight(Size::new(900.0, 30.0)),
        );
        let bounds = Element::cached_child_bounds(&element);

        assert_eq!(bounds.len(), 3);
        assert!(
            (bounds[0].width() - 300.0).abs() < 0.01,
            "labeled flex child 0 width = {} (want 300)",
            bounds[0].width()
        );
        assert!((bounds[1].width() - 300.0).abs() < 0.01);
        assert!((bounds[2].width() - 300.0).abs() < 0.01);
    }
}
