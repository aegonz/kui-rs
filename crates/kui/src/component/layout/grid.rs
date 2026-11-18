//! `Grid`: a CSS-grid-inspired 2D layout container.
//!
//! Unlike [`LazyVGrid`](super::LazyVGrid), which arranges children in column
//! templates with auto-flow row indexing, [`Grid`] is a true 2D placement
//! grid with explicit row/column tracks and per-child area placement.
//!
//! # Track sizing
//!
//! Each axis takes a list of [`Track`] values. The supported track kinds are:
//!
//! - [`Track::Fixed(w)`] — exact size in points.
//! - [`Track::Fr(weight)`] — fractional share of the *remaining* space
//!   after fixed and auto tracks are subtracted. Mirrors CSS Grid's `1fr`
//!   unit. Tracks with the same weight get equal shares.
//! - [`Track::Auto`] — fit to content. The grid measures every child whose
//!   area touches this track with an unconstrained proposal on this axis,
//!   then sizes the track to the largest natural extent across those
//!   children, distributed equally if a child spans multiple Auto tracks.
//!
//! # Placement
//!
//! Each child is paired with a [`GridArea`] that declares which row span
//! and column span it occupies. [`GridArea::at(row, col)`] places a child
//! at a single cell; [`GridArea::area(rows, cols)`] places it across an
//! inclusive 2D range; [`GridArea::auto()`] uses row-major auto-flow to
//! pick the next free `1×1` slot.
//!
//! # Implicit rows
//!
//! If a child is placed at a row index past the declared row tracks, the
//! grid grows implicit `Auto` rows on demand. This matches CSS Grid's
//! `grid-auto-rows: auto` default. Columns never grow implicitly; out-of-
//! range column placements are clamped to the last declared column.
//!
//! # Overflow
//!
//! If the resolved track total exceeds the grid's available size, the
//! excess is reported via the [`overflow sink`](crate::layout::install_overflow_sink) (same
//! channel that Stack uses for `StackOverflowBehavior::Visible`). The grid
//! itself does not panic and does not clip.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::layout::{Grid, GridArea, Track};
//! use kui::component::primitives::RectView;
//! use kui::style::Color;
//!
//! Grid::new()
//!     .columns([Track::Fixed(240.0), Track::Fr(1.0), Track::Fr(2.0)])
//!     .rows([Track::Auto, Track::Fr(1.0)])
//!     .gap(8.0)
//!     .item(
//!         RectView::filled(Color::RED),
//!         GridArea::columns(0..=0).rows(0..=1),
//!     )
//!     .item(
//!         RectView::filled(Color::GREEN),
//!         GridArea::row(0).columns(1..=2),
//!     )
//!     .item(RectView::filled(Color::BLUE), GridArea::at(1, 1))
//!     .item(RectView::filled(Color::BLACK), GridArea::at(1, 2));
//! ```

use std::ops::RangeInclusive;

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, RebuildOutcome, View,
};
use crate::interaction::ElementId;
use crate::layout::{
    BoxConstraints, LayoutOverflowEvent, Point, Rect, Size, Transform2D, record_overflow,
};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A track template entry for one axis of a [`Grid`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Track {
    /// Exact size in points. Never grows or shrinks.
    Fixed(f32),
    /// Fractional share of the space remaining after fixed and auto tracks.
    /// A weight of `0.0` participates but receives no space; non-zero
    /// weights share leftover space proportionally.
    Fr(f32),
    /// Sized to fit the natural extent of children whose area touches the
    /// track. Equivalent to CSS `max-content` for V1.
    Auto,
}

impl Track {
    /// `Fixed(size)` shorthand.
    #[inline]
    pub const fn fixed(size: f32) -> Self {
        Self::Fixed(size)
    }

    /// `Fr(1.0)` shorthand — one fractional unit of leftover space.
    #[inline]
    pub const fn fr() -> Self {
        Self::Fr(1.0)
    }

    /// `Fr(weight)` shorthand.
    #[inline]
    pub const fn frac(weight: f32) -> Self {
        Self::Fr(weight)
    }

    /// `Auto` shorthand — fit to content.
    #[inline]
    pub const fn auto() -> Self {
        Self::Auto
    }
}

/// One axis of a [`GridArea`]: either auto-placed or explicitly anchored.
#[derive(Debug, Clone, Copy, PartialEq)]
enum AreaAxis {
    /// Auto-placed at the next free `1×1` slot on this axis.
    Auto,
    /// Explicit `[start, start + span)` placement, both 0-indexed.
    Explicit { start: usize, span: usize },
}

impl AreaAxis {
    #[inline]
    const fn explicit(start: usize, span: usize) -> Self {
        Self::Explicit { start, span }
    }
}

/// Where a child sits in the parent [`Grid`].
///
/// Both axes default to [`AreaAxis::Auto`]; the chainable [`Self::rows`],
/// [`Self::columns`], [`Self::row`], and [`Self::column`] modifiers override
/// the corresponding axis with explicit placement.
#[derive(Debug, Clone, Copy)]
pub struct GridArea {
    row: AreaAxis,
    column: AreaAxis,
}

impl GridArea {
    /// Fully auto-placed. The grid picks the next free `1×1` cell in
    /// row-major declaration order.
    #[inline]
    #[must_use]
    pub const fn auto() -> Self {
        Self {
            row: AreaAxis::Auto,
            column: AreaAxis::Auto,
        }
    }

    /// Place at a single cell `(row, col)`. Spans `1×1`.
    #[inline]
    #[must_use]
    pub const fn at(row: usize, col: usize) -> Self {
        Self {
            row: AreaAxis::explicit(row, 1),
            column: AreaAxis::explicit(col, 1),
        }
    }

    /// Place over a 2D inclusive area `[rows] × [cols]`.
    #[must_use]
    pub fn area(rows: RangeInclusive<usize>, cols: RangeInclusive<usize>) -> Self {
        Self {
            row: AreaAxis::explicit(*rows.start(), rows.end().saturating_sub(*rows.start()) + 1),
            column: AreaAxis::explicit(*cols.start(), cols.end().saturating_sub(*cols.start()) + 1),
        }
    }

    /// Shorthand for `.columns(col..=col)` on an otherwise-auto area.
    #[inline]
    #[must_use]
    pub fn column(col: usize) -> Self {
        Self::auto().columns(col..=col)
    }

    /// Shorthand for `.rows(row..=row)` on an otherwise-auto area.
    #[inline]
    #[must_use]
    pub fn row(row: usize) -> Self {
        Self::auto().rows(row..=row)
    }

    /// Set the column placement to `[cols]` (inclusive).
    #[must_use]
    pub fn columns(mut self, cols: RangeInclusive<usize>) -> Self {
        self.column =
            AreaAxis::explicit(*cols.start(), cols.end().saturating_sub(*cols.start()) + 1);
        self
    }

    /// Set the row placement to `[rows]` (inclusive).
    #[must_use]
    pub fn rows(mut self, rows: RangeInclusive<usize>) -> Self {
        self.row = AreaAxis::explicit(*rows.start(), rows.end().saturating_sub(*rows.start()) + 1);
        self
    }
}

impl Default for GridArea {
    #[inline]
    fn default() -> Self {
        Self::auto()
    }
}

/// Resolved placement after auto-flow: a half-open 2D rect over the cell
/// indices, inclusive of `start` and exclusive of `start + span`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ResolvedArea {
    row_start: usize,
    row_span: usize,
    col_start: usize,
    col_span: usize,
}

impl ResolvedArea {
    #[inline]
    const fn row_end(&self) -> usize {
        self.row_start + self.row_span
    }

    #[inline]
    const fn col_end(&self) -> usize {
        self.col_start + self.col_span
    }
}

/// A CSS-grid-style 2D layout container.
///
/// See module-level docs for an overview and example.
pub struct Grid {
    columns: Vec<Track>,
    rows: Vec<Track>,
    column_gap: f32,
    row_gap: f32,
    items: Vec<GridItemSpec>,
}

struct GridItemSpec {
    view: Box<dyn AnyView>,
    area: GridArea,
}

impl Grid {
    /// Create an empty grid with no tracks and no children. Default gaps
    /// are zero on both axes; declared rows are an empty slice (implicit
    /// `Auto` rows grow on demand as children are placed).
    #[inline]
    #[must_use]
    pub fn new() -> Self {
        Self {
            columns: Vec::new(),
            rows: Vec::new(),
            column_gap: 0.0,
            row_gap: 0.0,
            items: Vec::new(),
        }
    }

    /// Set the column track template.
    #[must_use]
    pub fn columns(mut self, tracks: impl IntoIterator<Item = Track>) -> Self {
        self.columns = tracks.into_iter().collect();
        self
    }

    /// Set the row track template. If a child is placed past the last
    /// declared row, implicit `Auto` rows grow on demand.
    #[must_use]
    pub fn rows(mut self, tracks: impl IntoIterator<Item = Track>) -> Self {
        self.rows = tracks.into_iter().collect();
        self
    }

    /// Set both row and column gap.
    #[inline]
    #[must_use]
    pub fn gap(mut self, gap: f32) -> Self {
        self.column_gap = gap;
        self.row_gap = gap;
        self
    }

    /// Set the gap between columns.
    #[inline]
    #[must_use]
    pub fn column_gap(mut self, gap: f32) -> Self {
        self.column_gap = gap;
        self
    }

    /// Set the gap between rows.
    #[inline]
    #[must_use]
    pub fn row_gap(mut self, gap: f32) -> Self {
        self.row_gap = gap;
        self
    }

    /// Add a child view at the given grid area.
    #[must_use]
    pub fn item<V: View + 'static>(mut self, view: V, area: GridArea) -> Self {
        self.items.push(GridItemSpec {
            view: Box::new(view),
            area,
        });
        self
    }
}

impl Default for Grid {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl View for Grid {
    type Element = GridElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let children: Vec<ElementNode> = self
            .items
            .iter()
            .map(|item| item.view.build_any(ctx))
            .collect();
        let areas: Vec<GridArea> = self.items.iter().map(|item| item.area).collect();
        GridElement {
            id: ElementId::new(),
            columns: self.columns.clone(),
            rows: self.rows.clone(),
            column_gap: self.column_gap,
            row_gap: self.row_gap,
            areas,
            children,
            resolved_areas: Vec::new(),
            child_bounds: Vec::new(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        View::rebuild_outcome(self, element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let columns_changed = element.columns != self.columns;
        let rows_changed = element.rows != self.rows;
        let column_gap_changed = (element.column_gap - self.column_gap).abs() > f32::EPSILON;
        let row_gap_changed = (element.row_gap - self.row_gap).abs() > f32::EPSILON;
        let items_changed = element.children.len() != self.items.len();

        element.columns = self.columns.clone();
        element.rows = self.rows.clone();
        element.column_gap = self.column_gap;
        element.row_gap = self.row_gap;

        let mut child_outcome = RebuildOutcome::NoChange;
        let mut areas_changed = items_changed;
        if !items_changed {
            // Same item count — reconcile each child in place through the
            // child-slot protocol (audit C-003 sweep): dirty-skip for
            // clean children, current-element / slot-counter bookkeeping,
            // and honest per-child outcomes folded into the grid's own
            // (the old direct `rebuild_any` swallowed child results, so
            // a content-only child change reported `changed = false` and
            // relayout was skipped). Area changes are tracked by struct
            // equality on (row, col) pairs.
            for (i, item) in self.items.iter().enumerate() {
                let prev_area = element.areas.get(i).copied().unwrap_or_default();
                if !areas_equal(prev_area, item.area) {
                    areas_changed = true;
                }
                let (outcome, type_matched) = Reconciler::reconcile_any_with_outcome(
                    item.view.as_ref(),
                    element.children[i].as_mut(),
                    ctx,
                );
                if type_matched {
                    child_outcome = child_outcome.merge(outcome);
                } else {
                    // Type mismatch — replace through the blessed deep
                    // teardown so the old subtree's state slots,
                    // subscriptions, and on_unmount hooks are not leaked.
                    let mut new_child = item.view.build_any(ctx);
                    let _ = Reconciler::reconcile_any(item.view.as_ref(), new_child.as_mut(), ctx);
                    let mut old = std::mem::replace(&mut element.children[i], new_child);
                    let lifecycle_ctx = ctx.lifecycle_context();
                    Reconciler::unmount_tree_with_cleanup(
                        old.as_mut(),
                        ctx.state_storage(),
                        lifecycle_ctx.runtime(),
                    );
                    child_outcome = RebuildOutcome::StructureChanged;
                }
            }
            element.areas = self.items.iter().map(|item| item.area).collect();
        } else {
            element.areas = self.items.iter().map(|item| item.area).collect();
            // Item count changed — the slot list is rebuilt. The old
            // children are consumed HERE and no later host walk sees
            // them, so they must go through the blessed deep teardown
            // rather than a silent drop (audit C-003 sweep).
            let old_children = std::mem::replace(
                &mut element.children,
                self.items
                    .iter()
                    .map(|item| Reconciler::build_settled(item.view.as_ref(), ctx))
                    .collect(),
            );
            let lifecycle_ctx = ctx.lifecycle_context();
            for mut old in old_children {
                Reconciler::unmount_tree_with_cleanup(
                    old.as_mut(),
                    ctx.state_storage(),
                    lifecycle_ctx.runtime(),
                );
            }
            child_outcome = RebuildOutcome::StructureChanged;
        }

        let config_changed =
            columns_changed || rows_changed || column_gap_changed || row_gap_changed;

        let own_outcome = if items_changed {
            RebuildOutcome::StructureChanged
        } else if config_changed || areas_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        let outcome = child_outcome.merge(own_outcome);

        element.dirty.clear_rebuild();
        if outcome.any_change() {
            element.dirty.mark_layout();
        }
        outcome
    }
}

#[inline]
fn areas_equal(a: GridArea, b: GridArea) -> bool {
    a.row == b.row && a.column == b.column
}

/// Element backing [`Grid`].
pub struct GridElement {
    id: ElementId,
    columns: Vec<Track>,
    rows: Vec<Track>,
    column_gap: f32,
    row_gap: f32,
    areas: Vec<GridArea>,
    children: Vec<ElementNode>,
    /// Resolved placements after auto-flow, one per child, in declaration order.
    resolved_areas: Vec<ResolvedArea>,
    /// Final local pixel bounds for each child, in declaration order.
    child_bounds: Vec<Rect>,
    dirty: DirtyFlags,
}

impl GridElement {
    /// Resolved column count after the most-recent layout pass.
    #[inline]
    #[must_use]
    pub fn resolved_column_count(&self) -> usize {
        self.columns.len()
    }

    /// Resolved row count after the most-recent layout pass (including
    /// implicit rows grown to fit out-of-range placements).
    #[must_use]
    pub fn resolved_row_count(&self) -> usize {
        let declared = self.rows.len();
        let implicit_max = self
            .resolved_areas
            .iter()
            .map(ResolvedArea::row_end)
            .max()
            .unwrap_or(0);
        declared.max(implicit_max)
    }

    /// Pass 1 of CSS Grid track sizing: measure each child with an
    /// unconstrained proposal, then distribute its natural size across
    /// the Auto columns / rows inside its span. Children that span no
    /// Auto track contribute nothing. Returns
    /// `(col_auto_intrinsics, row_auto_intrinsics)` parallel to
    /// `self.columns` and `full_rows`.
    fn collect_grid_auto_intrinsics(
        &mut self,
        ctx: &mut LayoutCtx,
        full_rows: &[Track],
        num_rows: usize,
    ) -> (Vec<f32>, Vec<f32>) {
        let any_auto_column = self.columns.iter().any(|t| matches!(t, Track::Auto));
        let any_auto_row = full_rows.iter().any(|t| matches!(t, Track::Auto));
        let mut col_auto_intrinsics: Vec<f32> = vec![0.0; self.columns.len()];
        let mut row_auto_intrinsics: Vec<f32> = vec![0.0; num_rows];

        if !any_auto_column && !any_auto_row {
            return (col_auto_intrinsics, row_auto_intrinsics);
        }

        for (i, child) in self.children.iter_mut().enumerate() {
            let area = self.resolved_areas[i];
            // Unconstrained dry-measure for Auto track sizing. The final
            // `place_grid_children` pass re-lays each child at its tight cell
            // rect (a different constraint → a cache miss that supersedes this).
            let size = ctx.layout_child(child, BoxConstraints::unbounded(), true);

            if any_auto_column {
                distribute_auto_intrinsic(
                    &mut col_auto_intrinsics,
                    &self.columns,
                    area.col_start..area.col_end(),
                    area.col_span,
                    size.width,
                    self.column_gap,
                );
            }

            if any_auto_row {
                distribute_auto_intrinsic(
                    &mut row_auto_intrinsics,
                    full_rows,
                    area.row_start..area.row_end(),
                    area.row_span,
                    size.height,
                    self.row_gap,
                );
            }
        }

        (col_auto_intrinsics, row_auto_intrinsics)
    }

    /// Pass 2 of CSS Grid track sizing: lay out every child at the
    /// pixel rect derived from its resolved area and the already-sized
    /// `tracks`. The grid is authoritative on cell size — children
    /// receive an `Exact(w, h)` proposal and their reported size from
    /// this final measure is discarded.
    fn place_grid_children(&mut self, ctx: &mut LayoutCtx, tracks: GridTrackLayout<'_>) {
        self.child_bounds.clear();
        self.child_bounds.reserve(self.children.len());
        for (i, child) in self.children.iter_mut().enumerate() {
            let area = self.resolved_areas[i];
            let x = tracks.column_offsets[area.col_start];
            let y = tracks.row_offsets[area.row_start];
            let w = span_size(
                tracks.column_widths,
                area.col_start,
                area.col_span,
                self.column_gap,
            );
            let h = span_size(
                tracks.row_heights,
                area.row_start,
                area.row_span,
                self.row_gap,
            );
            // Grid is authoritative on cell size: lay the child out tightly to
            // its cell rect (the owner caches its subtree) and store its LOCAL
            // bounds. Folds in the old `layout_children` positioning.
            let _ = ctx.layout_child(child, BoxConstraints::tight(Size::new(w, h)), true);
            self.child_bounds.push(Rect::from_xywh(x, y, w, h));
        }
    }
}

/// Pre-resolved per-track sizes + cumulative edge offsets the grid's
/// child-placement pass consumes. Bundled to keep
/// [`GridElement::place_grid_children`]'s arg count under the clippy
/// `too_many_arguments` cap.
struct GridTrackLayout<'a> {
    column_widths: &'a [f32],
    row_heights: &'a [f32],
    column_offsets: &'a [f32],
    row_offsets: &'a [f32],
}

/// Spread one child's natural axis size across the Auto tracks inside
/// its span. Conservative V1 simplification: subtract only the fixed
/// contribution from sibling tracks; `fr` tracks contribute zero until
/// leftover distribution.
fn distribute_auto_intrinsic(
    intrinsics: &mut [f32],
    template: &[Track],
    span: std::ops::Range<usize>,
    span_count: usize,
    natural_size: f32,
    gap: f32,
) {
    let auto_in_span: Vec<usize> = span
        .clone()
        .filter(|i| matches!(template.get(*i), Some(Track::Auto)))
        .collect();
    if auto_in_span.is_empty() {
        return;
    }
    let mut fixed_in_span = 0.0;
    for i in span {
        if let Some(Track::Fixed(value)) = template.get(i) {
            fixed_in_span += *value;
        }
    }
    let gap_in_span = gap * (span_count.saturating_sub(1) as f32);
    let share_total = (natural_size - fixed_in_span - gap_in_span).max(0.0);
    let share_per = share_total / auto_in_span.len() as f32;
    for i in auto_in_span {
        intrinsics[i] = intrinsics[i].max(share_per);
    }
}

/// Emit `LayoutOverflowEvent`s when the grid's intrinsic main / cross
/// extent exceeds the proposal's max. Reported once per overflowed
/// axis with the actual overflow delta as `child_size`.
fn report_grid_overflow(
    available_width: Option<f32>,
    available_height: Option<f32>,
    intrinsic_width: f32,
    intrinsic_height: f32,
) {
    if let Some(max_w) = available_width
        && intrinsic_width > max_w + f32::EPSILON
    {
        record_overflow(LayoutOverflowEvent {
            container_type: "Grid",
            container_origin: Point::ZERO,
            container_size: Size::new(max_w, intrinsic_height),
            local_origin: Point::new(intrinsic_width, 0.0),
            child_size: Size::new(intrinsic_width - max_w, intrinsic_height),
        });
    }
    if let Some(max_h) = available_height
        && intrinsic_height > max_h + f32::EPSILON
    {
        record_overflow(LayoutOverflowEvent {
            container_type: "Grid",
            container_origin: Point::ZERO,
            container_size: Size::new(intrinsic_width, max_h),
            local_origin: Point::new(0.0, intrinsic_height),
            child_size: Size::new(intrinsic_width, intrinsic_height - max_h),
        });
    }
}

impl Element for GridElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if self.children.is_empty() || self.columns.is_empty() {
            self.resolved_areas.clear();
            self.child_bounds.clear();
            return constraints.constrain(Size::ZERO);
        }

        // Resolve auto-flow placement once per layout pass. This depends
        // only on `areas` + track counts, so caching it across layouts of
        // the same configuration is straightforward (skipped for V1 — the
        // computation is `O(items * cols)`).
        self.resolved_areas = resolve_placements(&self.areas, self.columns.len());

        let num_rows = {
            let declared = self.rows.len();
            let implicit_max = self
                .resolved_areas
                .iter()
                .map(ResolvedArea::row_end)
                .max()
                .unwrap_or(0);
            declared.max(implicit_max)
        };

        // Build a full row template — declared rows, then implicit Auto rows.
        let mut full_rows: Vec<Track> = self.rows.clone();
        full_rows.resize(num_rows, Track::Auto);

        // Available main-axis bounds (None == unbounded on that axis).
        let available_width = constraints
            .has_bounded_width()
            .then_some(constraints.max.width);
        let available_height = constraints
            .has_bounded_height()
            .then_some(constraints.max.height);

        let (col_auto_intrinsics, row_auto_intrinsics) =
            self.collect_grid_auto_intrinsics(ctx, &full_rows, num_rows);

        let total_col_gap = self.column_gap * (self.columns.len().saturating_sub(1) as f32);
        let total_row_gap = self.row_gap * (num_rows.saturating_sub(1) as f32);

        let column_widths = resolve_tracks(
            &self.columns,
            &col_auto_intrinsics,
            available_width.map(|w| (w - total_col_gap).max(0.0)),
        );
        let row_heights = resolve_tracks(
            &full_rows,
            &row_auto_intrinsics,
            available_height.map(|h| (h - total_row_gap).max(0.0)),
        );

        let column_offsets = cumulative_offsets(&column_widths, self.column_gap);
        let row_offsets = cumulative_offsets(&row_heights, self.row_gap);

        self.place_grid_children(
            ctx,
            GridTrackLayout {
                column_widths: &column_widths,
                row_heights: &row_heights,
                column_offsets: &column_offsets,
                row_offsets: &row_offsets,
            },
        );

        let intrinsic_width = column_widths.iter().sum::<f32>() + total_col_gap;
        let intrinsic_height = row_heights.iter().sum::<f32>() + total_row_gap;

        report_grid_overflow(
            available_width,
            available_height,
            intrinsic_width,
            intrinsic_height,
        );

        self.dirty.clear_layout();
        constraints.constrain(Size::new(intrinsic_width, intrinsic_height))
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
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

impl EventHandler for GridElement {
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

        // Iterate in reverse declaration order so later items (visually on
        // top under z-overlap) get first crack at pointer events.
        for (child, child_bounds) in self
            .children
            .iter_mut()
            .rev()
            .zip(self.child_bounds.iter().rev())
        {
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

/// Compute cumulative edge offsets `[0, t0 + gap, t0 + gap + t1 + gap, ...]`.
/// Returns `tracks.len() + 1` entries; the last entry is the total extent
/// minus the trailing gap (which is added back by the caller via
/// `intrinsic_width = sum(tracks) + total_gap`).
fn cumulative_offsets(tracks: &[f32], gap: f32) -> Vec<f32> {
    let mut offsets = Vec::with_capacity(tracks.len() + 1);
    let mut cursor = 0.0_f32;
    offsets.push(cursor);
    for (i, t) in tracks.iter().enumerate() {
        cursor += t;
        if i + 1 < tracks.len() {
            cursor += gap;
        }
        offsets.push(cursor);
    }
    offsets
}

/// Size of a contiguous track span: `sum(tracks[start..start+span])` plus
/// the `span - 1` interior gaps. Out-of-range spans are clamped.
fn span_size(tracks: &[f32], start: usize, span: usize, gap: f32) -> f32 {
    if span == 0 || start >= tracks.len() {
        return 0.0;
    }
    let end = (start + span).min(tracks.len());
    let actual_span = end - start;
    let track_total: f32 = tracks[start..end].iter().sum();
    track_total + gap * (actual_span.saturating_sub(1) as f32)
}

/// Resolve a track template to pixel sizes.
///
/// - `Fixed(w)` returns `w`.
/// - `Auto` returns `auto_intrinsic[i]` (or 0 if not provided).
/// - `Fr(weight)` divides the leftover (`available - fixed_total -
///   auto_total`) proportional to its weight. If `available` is `None`,
///   `Fr` tracks fall back to zero size (no leftover concept under
///   unconstrained measure).
///
/// Returns one width per input track.
fn resolve_tracks(template: &[Track], auto_intrinsic: &[f32], available: Option<f32>) -> Vec<f32> {
    let n = template.len();
    let mut sizes = vec![0.0_f32; n];

    let mut fixed_total = 0.0_f32;
    let mut auto_total = 0.0_f32;
    let mut fr_weight_total = 0.0_f32;

    for (i, track) in template.iter().enumerate() {
        match *track {
            Track::Fixed(w) => {
                sizes[i] = w.max(0.0);
                fixed_total += sizes[i];
            }
            Track::Auto => {
                sizes[i] = auto_intrinsic.get(i).copied().unwrap_or(0.0).max(0.0);
                auto_total += sizes[i];
            }
            Track::Fr(weight) => {
                fr_weight_total += weight.max(0.0);
            }
        }
    }

    if let Some(avail) = available
        && fr_weight_total > 0.0
    {
        let leftover = (avail - fixed_total - auto_total).max(0.0);
        let per_unit = leftover / fr_weight_total;
        for (i, track) in template.iter().enumerate() {
            if let Track::Fr(weight) = *track {
                sizes[i] = (weight.max(0.0) * per_unit).max(0.0);
            }
        }
    }
    sizes
}

/// Resolve every child's `GridArea` to a concrete `ResolvedArea`.
///
/// Explicit placements pass through unchanged (clamped to the column count
/// and, for now, accepted at any row). Children with an `Auto` axis use
/// row-major auto-flow over a 2D occupancy bitmap that grows on demand.
fn resolve_placements(areas: &[GridArea], num_columns: usize) -> Vec<ResolvedArea> {
    if areas.is_empty() || num_columns == 0 {
        return Vec::new();
    }
    let mut resolved: Vec<ResolvedArea> = Vec::with_capacity(areas.len());
    // Occupancy: row-major flat vec of bool, grown as needed.
    let mut occupied: Vec<bool> = Vec::new();
    let mut auto_cursor: (usize, usize) = (0, 0); // (row, col)

    for area in areas {
        let resolved_area = place_one_area(area, num_columns, &mut occupied, &mut auto_cursor);
        mark_occupied(&mut occupied, resolved_area, num_columns);
        resolved.push(resolved_area);
    }

    resolved
}

/// Grow the row-major occupancy bitmap so it has space for at least
/// `target_rows` complete rows of `num_columns` cells each. New cells
/// default to unoccupied.
fn ensure_rows(occupied: &mut Vec<bool>, num_columns: usize, target_rows: usize) {
    let needed = target_rows * num_columns;
    if occupied.len() < needed {
        occupied.resize(needed, false);
    }
}

/// Whether every cell touched by `area` is currently unoccupied. Cells
/// past the end of `occupied` count as unoccupied (the caller is
/// expected to grow the map before marking).
fn is_free(occupied: &[bool], area: ResolvedArea, num_columns: usize) -> bool {
    for r in area.row_start..area.row_end() {
        for c in area.col_start..area.col_end() {
            let idx = r * num_columns + c;
            if occupied.get(idx).copied().unwrap_or(false) {
                return false;
            }
        }
    }
    true
}

/// Mark every cell touched by `area` as occupied. Out-of-bounds cells
/// are skipped silently — the caller is expected to have grown the
/// map via [`ensure_rows`] before calling.
fn mark_occupied(occupied: &mut [bool], area: ResolvedArea, num_columns: usize) {
    for r in area.row_start..area.row_end() {
        for c in area.col_start..area.col_end() {
            let idx = r * num_columns + c;
            if idx < occupied.len() {
                occupied[idx] = true;
            }
        }
    }
}

/// Dispatch one `GridArea` to its placement strategy based on which
/// axes are explicit. Advances `auto_cursor` for the
/// (Auto-row, Auto-col) row-major-scan strategy; the other variants
/// leave the cursor alone.
fn place_one_area(
    area: &GridArea,
    num_columns: usize,
    occupied: &mut Vec<bool>,
    auto_cursor: &mut (usize, usize),
) -> ResolvedArea {
    match (area.row, area.column) {
        (
            AreaAxis::Explicit {
                start: rs,
                span: rsp,
            },
            AreaAxis::Explicit {
                start: cs,
                span: csp,
            },
        ) => place_explicit_explicit(rs, rsp, cs, csp, num_columns, occupied),
        (
            AreaAxis::Explicit {
                start: rs,
                span: rsp,
            },
            AreaAxis::Auto,
        ) => place_explicit_row_auto_col(rs, rsp, num_columns, occupied),
        (
            AreaAxis::Auto,
            AreaAxis::Explicit {
                start: cs,
                span: csp,
            },
        ) => place_auto_row_explicit_col(cs, csp, num_columns, occupied, *auto_cursor),
        (AreaAxis::Auto, AreaAxis::Auto) => place_auto_auto(num_columns, occupied, auto_cursor),
    }
}

/// Both axes explicit: clamp the column anchor to the track count and
/// return the resolved rect. Grows the occupancy map to fit `row_end`.
fn place_explicit_explicit(
    rs: usize,
    rsp: usize,
    cs: usize,
    csp: usize,
    num_columns: usize,
    occupied: &mut Vec<bool>,
) -> ResolvedArea {
    let csp = csp.max(1);
    let col_start = cs.min(num_columns.saturating_sub(1));
    let col_span = csp.min(num_columns - col_start).max(1);
    let rsp = rsp.max(1);
    let a = ResolvedArea {
        row_start: rs,
        row_span: rsp,
        col_start,
        col_span,
    };
    ensure_rows(occupied, num_columns, a.row_end());
    a
}

/// Explicit row, auto column: scan columns left-to-right in `rs` for
/// the first free 1-wide slot. Falls back to col 0 if every column is
/// occupied (caller is responsible for grid sanity in that case).
fn place_explicit_row_auto_col(
    rs: usize,
    rsp: usize,
    num_columns: usize,
    occupied: &mut Vec<bool>,
) -> ResolvedArea {
    let rsp = rsp.max(1);
    ensure_rows(occupied, num_columns, rs + rsp);
    let mut placed = ResolvedArea {
        row_start: rs,
        row_span: rsp,
        col_start: 0,
        col_span: 1,
    };
    for c in 0..num_columns {
        placed.col_start = c;
        if is_free(occupied, placed, num_columns) {
            break;
        }
    }
    placed
}

/// Auto row, explicit column: walk rows downward from the auto
/// cursor's current row looking for the first row where the
/// explicit column span is free. Grows the occupancy map per row.
fn place_auto_row_explicit_col(
    cs: usize,
    csp: usize,
    num_columns: usize,
    occupied: &mut Vec<bool>,
    auto_cursor: (usize, usize),
) -> ResolvedArea {
    let csp = csp.max(1);
    let col_start = cs.min(num_columns.saturating_sub(1));
    let col_span = csp.min(num_columns - col_start).max(1);
    let mut row = auto_cursor.0;
    loop {
        ensure_rows(occupied, num_columns, row + 1);
        let candidate = ResolvedArea {
            row_start: row,
            row_span: 1,
            col_start,
            col_span,
        };
        if is_free(occupied, candidate, num_columns) {
            return candidate;
        }
        row += 1;
    }
}

/// Both axes auto: row-major scan from `auto_cursor` for the next
/// free 1×1 cell, wrapping rows at `num_columns`. Updates
/// `auto_cursor` to one past the placed cell so subsequent auto
/// items continue from there.
fn place_auto_auto(
    num_columns: usize,
    occupied: &mut Vec<bool>,
    auto_cursor: &mut (usize, usize),
) -> ResolvedArea {
    let (mut row, mut col) = *auto_cursor;
    loop {
        if col >= num_columns {
            row += 1;
            col = 0;
        }
        ensure_rows(occupied, num_columns, row + 1);
        let idx = row * num_columns + col;
        if !occupied[idx] {
            *auto_cursor = (row, col + 1);
            return ResolvedArea {
                row_start: row,
                row_span: 1,
                col_start: col,
                col_span: 1,
            };
        }
        col += 1;
    }
}

#[cfg(test)]
mod tests;
