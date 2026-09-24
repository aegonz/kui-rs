//! Grid layout for arranging children in rows and columns.
//!
//! The grid is a pure layout primitive (like HStack/VStack) that accepts view children
//! and arranges them based on their placement metadata. It does NOT own widgets,
//! only arranges view children.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::layout::{Grid, GridTrack, GridCell};
//!
//! Grid::new(
//!     vec![GridTrack::fraction(1.0), GridTrack::fraction(2.0)],
//!     vec![GridTrack::fixed(100.0), GridTrack::auto()],
//! )
//! .spacing(8.0)
//! .child(GridCell::new(MyView::new(), 0..1, 0..1))
//! .child(GridCell::new(OtherView::new(), 1..2, 0..2))
//! ```

use kui::LifecycleContext;
use kui::component::ElementNode;
use kui::interaction::ElementId;
use std::ops::Range;

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, EventContext, EventHandler, EventOutcome,
    InputEvent, Lifecycle, RetainedRemovals, View,
};
use kui::input::MouseButton;
use kui::layout::{BoxConstraints, LayoutCtx, Point, Rect, Size};
use kui::reconciler::Reconciler;
use kui::render::RenderContext;

/// Size specification for a grid track (row or column).
#[derive(Clone, Debug, PartialEq)]
pub enum GridTrackSize {
    /// Fixed size in pixels.
    Fixed(f32),
    /// Fractional size (like CSS fr units). Takes remaining space proportionally.
    Fraction(f32),
    /// Size to fit content (uses child's preferred size).
    Auto,
}

impl Default for GridTrackSize {
    fn default() -> Self {
        Self::Fraction(1.0)
    }
}

/// A grid track (row or column) with size and optional constraints.
#[derive(Clone, Debug, PartialEq)]
pub struct GridTrack {
    /// How the track should be sized.
    pub size: GridTrackSize,
    /// Minimum size constraint.
    pub min: Option<f32>,
    /// Maximum size constraint.
    pub max: Option<f32>,
}

impl GridTrack {
    /// Create a track with fixed size.
    #[inline]
    pub fn fixed(size: f32) -> Self {
        Self {
            size: GridTrackSize::Fixed(size),
            min: None,
            max: None,
        }
    }

    /// Create a track with fractional size.
    #[inline]
    pub fn fraction(fr: f32) -> Self {
        Self {
            size: GridTrackSize::Fraction(fr),
            min: None,
            max: None,
        }
    }

    /// Create a track that sizes to fit content.
    #[inline]
    pub fn auto() -> Self {
        Self {
            size: GridTrackSize::Auto,
            min: None,
            max: None,
        }
    }

    /// Set minimum size constraint.
    #[inline]
    pub fn min_size(mut self, min: f32) -> Self {
        self.min = Some(min);
        self
    }

    /// Set maximum size constraint.
    #[inline]
    pub fn max_size(mut self, max: f32) -> Self {
        self.max = Some(max);
        self
    }
}

impl Default for GridTrack {
    fn default() -> Self {
        Self::fraction(1.0)
    }
}

/// Placement of a child in the grid.
#[derive(Clone, Debug, PartialEq)]
pub struct GridPlacement {
    /// Column range (start..end).
    pub column: Range<usize>,
    /// Row range (start..end).
    pub row: Range<usize>,
}

impl GridPlacement {
    /// Create a new placement.
    #[inline]
    pub fn new(column: Range<usize>, row: Range<usize>) -> Self {
        Self { column, row }
    }

    /// Create a placement for a single cell.
    #[inline]
    pub fn cell(column: usize, row: usize) -> Self {
        Self {
            column: column..column + 1,
            row: row..row + 1,
        }
    }

    /// Check if this placement spans multiple columns.
    #[inline]
    pub fn spans_columns(&self) -> bool {
        self.column.len() > 1
    }

    /// Check if this placement spans multiple rows.
    #[inline]
    pub fn spans_rows(&self) -> bool {
        self.row.len() > 1
    }
}

/// Constraint from a spanning child.
#[derive(Debug)]
struct SpanConstraint {
    /// Range of tracks that must satisfy the constraint.
    span: Range<usize>,
    /// Minimum sum of track sizes.
    min_sum: f32,
}

// ============================================================================
// Grid Interaction Types
// ============================================================================

/// Edge of a widget for resize operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeEdge {
    /// Left edge.
    Left,
    /// Right edge.
    Right,
    /// Top edge.
    Top,
    /// Bottom edge.
    Bottom,
    /// Top-left corner.
    TopLeft,
    /// Top-right corner.
    TopRight,
    /// Bottom-left corner.
    BottomLeft,
    /// Bottom-right corner.
    BottomRight,
}

/// Result of hit-testing the grid.
#[derive(Clone, Debug)]
pub enum GridHitResult {
    /// Hit a widget's content area.
    Widget {
        /// Index of the widget in the children list.
        index: usize,
        /// Position relative to the widget's bounds.
        local_pos: Point,
    },
    /// Hit a widget's resize handle.
    WidgetResizeHandle {
        /// Index of the widget.
        index: usize,
        /// Which edge/corner was hit.
        edge: ResizeEdge,
    },
    /// Hit a column divider (between columns).
    ColumnDivider {
        /// Index of the column to the left of the divider.
        index: usize,
    },
    /// Hit a row divider (between rows).
    RowDivider {
        /// Index of the row above the divider.
        index: usize,
    },
    /// Hit an empty cell.
    Empty {
        /// Column index.
        column: usize,
        /// Row index.
        row: usize,
    },
    /// Hit nothing (outside grid bounds).
    None,
}

/// Drag operation state.
#[derive(Clone, Debug)]
#[allow(clippy::enum_variant_names)] // Variants all end in "Resize" for clarity
enum DragState {
    /// Dragging a column divider.
    ColumnResize {
        /// Index of the column being resized.
        index: usize,
        /// Starting X position.
        start_x: f32,
        /// Original column sizes before drag.
        original_sizes: Vec<f32>,
    },
    /// Dragging a row divider.
    RowResize {
        /// Index of the row being resized.
        index: usize,
        /// Starting Y position.
        start_y: f32,
        /// Original row sizes before drag.
        original_sizes: Vec<f32>,
    },
    // Note: Widget resize is handled by GridItem directly (SE handle only).
    // Grid no longer manages widget resize state.
}

/// Preview state during drag - visual feedback only, no layout mutation.
#[derive(Clone, Debug, Default)]
struct DragPreview {
    /// Previewed column sizes (separate from actual).
    column_sizes: Option<Vec<f32>>,
    /// Previewed row sizes.
    row_sizes: Option<Vec<f32>>,
    // Note: Widget resize is now handled by GridItem directly.
}

/// A grid cell wrapper that positions a view in the grid.
#[derive(Clone)]
pub struct GridCell<V> {
    /// The wrapped view.
    child: V,
    /// Grid placement.
    placement: GridPlacement,
}

impl<V: View> GridCell<V> {
    /// Create a new grid cell.
    #[inline]
    pub fn new(child: V, column: Range<usize>, row: Range<usize>) -> Self {
        Self {
            child,
            placement: GridPlacement::new(column, row),
        }
    }

    /// Create a grid cell for a single cell position.
    #[inline]
    pub fn at(child: V, column: usize, row: usize) -> Self {
        Self {
            child,
            placement: GridPlacement::cell(column, row),
        }
    }
}

impl<V: View> View for GridCell<V> {
    type Element = GridCellElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        GridCellElement {
            id: ElementId::new(),
            child: self.child.build_any(ctx),
            placement: self.placement.clone(),
            bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let placement_changed = element.placement != self.placement;
        element.placement = self.placement.clone();

        // Use reconcile_any to properly clear child dirty flags
        let (child_changed, type_matched) =
            Reconciler::reconcile_any(&self.child, element.child.as_mut(), ctx);
        let changed = if type_matched {
            child_changed || placement_changed
        } else {
            // Type mismatch - unmount old, build new
            let old = std::mem::replace(&mut element.child, self.child.build_any(ctx));
            element.retained.retain_or_unmount(
                old,
                element.bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            true
        };

        // Clear our own dirty flag after rebuild completes
        element.dirty.clear_rebuild();
        changed
    }
}

/// Element backing for [`GridCell`].
pub struct GridCellElement {
    id: ElementId,
    /// The child element.
    child: ElementNode,
    /// Grid placement.
    placement: GridPlacement,
    /// Computed bounds from layout.
    bounds: Rect,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl Element for GridCellElement {
    fn element_id(&self) -> ElementId {
        self.id
    }

    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // GridCell just passes layout to its child (the owner lays the child's
        // subtree out + caches it). The cell's own size IS the child's size, and
        // the child sits at local origin filling the cell — fold the old
        // `layout_children` bounds-store (`Rect::new(ZERO, size)`) in here.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.bounds = Rect::new(Point::ZERO, child_size);
        constraints.constrain(child_size)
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

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// A grid layout that arranges children in rows and columns.
///
/// Pure layout primitive - does not own widgets, only arranges view children.
#[derive(Clone)]
pub struct Grid<C> {
    /// Child views (typically GridCell wrapped).
    children: C,
    /// Column track definitions.
    columns: Vec<GridTrack>,
    /// Row track definitions.
    rows: Vec<GridTrack>,
    /// Spacing between cells.
    spacing: f32,
    /// Whether the grid supports interactive resize.
    interactive: bool,
}

impl<C> Grid<C> {
    /// Create a new grid with the given columns, rows, and children.
    #[inline]
    pub fn new(columns: Vec<GridTrack>, rows: Vec<GridTrack>, children: C) -> Self {
        Self {
            children,
            columns,
            rows,
            spacing: 0.0,
            interactive: true,
        }
    }

    /// Set spacing between cells.
    #[inline]
    pub fn spacing(mut self, spacing: f32) -> Self {
        self.spacing = spacing;
        self
    }

    /// Set whether the grid is interactive (can resize tracks and cells).
    ///
    /// When interactive is `true` (the default), users can:
    /// - Drag grid lines to resize tracks
    /// - Drag widget edges to resize placements
    ///
    /// Set to `false` to disable all resize interactions.
    #[inline]
    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }
}

// Implement View for Grid with a single GridCell child
impl<V: View<Element = GridCellElement>> View for Grid<V> {
    type Element = GridElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let child = self.children.build(ctx);
        let placement = child.placement.clone();
        GridElement {
            id: ElementId::new(),
            children: vec![ElementNode::new(child)],
            placements: vec![placement],
            child_bounds_cache: vec![Rect::ZERO],
            columns: self.columns.clone(),
            rows: self.rows.clone(),
            spacing: self.spacing,
            column_sizes: Vec::new(),
            row_sizes: Vec::new(),
            last_available: Size::ZERO,
            bounds: Rect::ZERO,
            drag_state: None,
            drag_preview: DragPreview::default(),
            interactive: self.interactive,
            needs_layout: true,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let tracks_changed = element.columns != self.columns || element.rows != self.rows;
        element.columns = self.columns.clone();
        element.rows = self.rows.clone();
        element.spacing = self.spacing;
        element.interactive = self.interactive;

        // Invalidate layout if tracks changed
        if tracks_changed {
            element.column_sizes.clear();
            element.row_sizes.clear();
            element.needs_layout = true;
        }

        // Rebuild child - use reconcile_any to properly clear child dirty flags
        let changed = if element.children.is_empty() {
            let child = self.children.build(ctx);
            let placement = child.placement.clone();
            element.children.push(ElementNode::new(child));
            element.placements.push(placement);
            element.child_bounds_cache.push(Rect::ZERO);
            element.needs_layout = true;
            true
        } else {
            let (child_changed, type_matched) =
                Reconciler::reconcile_any(&self.children, element.children[0].as_mut(), ctx);
            if type_matched {
                // Successfully rebuilt in place - update placement from the cell
                if let Some(cell) = element.children[0]
                    .as_any()
                    .downcast_ref::<GridCellElement>()
                {
                    element.placements[0] = cell.placement.clone();
                }
                child_changed || tracks_changed
            } else {
                // Type mismatch - unmount old, build new
                let child = self.children.build(ctx);
                let placement = child.placement.clone();
                let old = std::mem::replace(&mut element.children[0], ElementNode::new(child));
                element.retained.retain_or_unmount(
                    old,
                    element
                        .child_bounds_cache
                        .first()
                        .copied()
                        .unwrap_or(Rect::ZERO),
                    ctx.transaction(),
                    &ctx.lifecycle_context(),
                );
                element.placements[0] = placement;
                element.needs_layout = true;
                true
            }
        };

        // Clear our own dirty flag after rebuild completes
        element.dirty.clear_rebuild();
        changed
    }
}

/// Wrapper for a dynamic list of grid cells.
///
/// Use this when constructing a [`Grid`] from a `Vec` of cells. The newtype
/// is required so that the `View` impl for `Grid<DynGridCells<V>>` does not
/// overlap with the generic `View` impl for `Grid<V>` from a downstream-crate
/// coherence perspective.
///
/// # Example
///
/// ```ignore
/// use kui_dashboard::{Grid, GridCell, DynGridCells};
///
/// let cells = DynGridCells(vec![
///     GridCell::at(my_view_a, 0, 0),
///     GridCell::at(my_view_b, 1, 0),
/// ]);
/// let grid = Grid::new(columns, rows, cells);
/// ```
pub struct DynGridCells<V>(pub Vec<V>);

impl<V> From<Vec<V>> for DynGridCells<V> {
    #[inline]
    fn from(cells: Vec<V>) -> Self {
        Self(cells)
    }
}

// Implement View for Grid with a dynamic list of GridCell children
impl<V: View<Element = GridCellElement>> View for Grid<DynGridCells<V>> {
    type Element = GridElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let mut children: Vec<ElementNode> = Vec::with_capacity(self.children.0.len());
        let mut placements: Vec<GridPlacement> = Vec::with_capacity(self.children.0.len());

        for child_view in &self.children.0 {
            let child = child_view.build(ctx);
            placements.push(child.placement.clone());
            children.push(ElementNode::new(child));
        }
        let child_count = children.len();

        GridElement {
            id: ElementId::new(),
            children,
            placements,
            child_bounds_cache: vec![Rect::ZERO; child_count],
            columns: self.columns.clone(),
            rows: self.rows.clone(),
            spacing: self.spacing,
            column_sizes: Vec::new(),
            row_sizes: Vec::new(),
            last_available: Size::ZERO,
            bounds: Rect::ZERO,
            drag_state: None,
            drag_preview: DragPreview::default(),
            interactive: self.interactive,
            needs_layout: true,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let tracks_changed = element.columns != self.columns || element.rows != self.rows;
        element.columns = self.columns.clone();
        element.rows = self.rows.clone();
        element.spacing = self.spacing;
        element.interactive = self.interactive;

        if tracks_changed {
            element.column_sizes.clear();
            element.row_sizes.clear();
            element.needs_layout = true;
        }

        // Positional reconcile (audit J7d): rebuild matching cells in
        // place so element identity and state survive a same-shape
        // rebuild. The old drain-rebuild tore down every cell each
        // pass, losing all element state. Mirrors the framework's
        // canonical `ViewTuple for Vec<Box<dyn AnyView>>` reconcile.
        let mut changed = tracks_changed;
        let mut structure_changed = false;
        let new_count = self.children.0.len();

        if element.children.len() != new_count {
            // Count change: framework-canonical drain + rebuild-all
            // (same semantics as the Vec<Box<dyn AnyView>> impl).
            for (index, child) in element.children.drain(..).enumerate() {
                element.retained.retain_or_unmount(
                    child,
                    element
                        .child_bounds_cache
                        .get(index)
                        .copied()
                        .unwrap_or(Rect::ZERO),
                    ctx.transaction(),
                    &ctx.lifecycle_context(),
                );
            }
            for child_view in &self.children.0 {
                element
                    .children
                    .push(ElementNode::new(child_view.build(ctx)));
            }
            structure_changed = true;
        } else {
            for (index, child_view) in self.children.0.iter().enumerate() {
                let (child_changed, type_matched) =
                    Reconciler::reconcile_any(child_view, element.children[index].as_mut(), ctx);
                if type_matched {
                    changed |= child_changed;
                } else {
                    // Type mismatch — replace via the blessed teardown.
                    let old = std::mem::replace(
                        &mut element.children[index],
                        ElementNode::new(child_view.build(ctx)),
                    );
                    element.retained.retain_or_unmount(
                        old,
                        element
                            .child_bounds_cache
                            .get(index)
                            .copied()
                            .unwrap_or(Rect::ZERO),
                        ctx.transaction(),
                        &ctx.lifecycle_context(),
                    );
                    structure_changed = true;
                }
            }
        }

        // Refresh the placement table from the reconciled cells and
        // invalidate layout only when geometry inputs actually moved.
        let new_placements: Vec<GridPlacement> = element
            .children
            .iter()
            .map(|child| {
                child
                    .as_any()
                    .downcast_ref::<GridCellElement>()
                    .map(|cell| cell.placement.clone())
                    .unwrap_or_else(|| GridPlacement::cell(0, 0))
            })
            .collect();
        let placements_changed = new_placements != element.placements;
        element.placements = new_placements;
        element.child_bounds_cache.resize(new_count, Rect::ZERO);

        if structure_changed || placements_changed {
            element.column_sizes.clear();
            element.row_sizes.clear();
            element.needs_layout = true;
            changed = true;
        }

        element.dirty.clear_rebuild();
        changed
    }
}

/// Element backing for [`Grid`].
pub struct GridElement {
    id: ElementId,
    /// Child cell elements (boxed for AnyElement compatibility).
    children: Vec<ElementNode>,
    /// Placement data for each child (parallel to children).
    placements: Vec<GridPlacement>,
    /// Cached child bounds from last layout.
    child_bounds_cache: Vec<Rect>,
    /// Column track definitions.
    columns: Vec<GridTrack>,
    /// Row track definitions.
    rows: Vec<GridTrack>,
    /// Spacing between cells.
    spacing: f32,
    /// Computed column sizes.
    column_sizes: Vec<f32>,
    /// Computed row sizes.
    row_sizes: Vec<f32>,
    /// Last available size for caching.
    last_available: Size,
    /// Grid bounds from last layout.
    bounds: Rect,
    /// Current drag operation state.
    drag_state: Option<DragState>,
    /// Preview state during drag.
    drag_preview: DragPreview,
    /// Whether the grid is interactive (can resize).
    interactive: bool,
    /// Whether layout needs recalculation.
    needs_layout: bool,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl GridElement {
    /// Size of divider hit area.
    const DIVIDER_HIT_SIZE: f32 = 6.0;
    /// Minimum track size during resize.
    const MIN_TRACK_SIZE: f32 = 20.0;
}

impl GridElement {
    /// Gather minimum size requirements from spanning children for columns.
    fn gather_column_constraints(&mut self, ctx: &mut LayoutCtx) -> Vec<SpanConstraint> {
        let mut constraints = Vec::new();

        for (i, placement) in self.placements.iter().enumerate() {
            if placement.spans_columns() {
                // Measure child's preferred width
                let min_width = if let Some(child) = self.children.get_mut(i) {
                    ctx.layout_child(child, BoxConstraints::unbounded(), true)
                        .width
                } else {
                    0.0
                };
                constraints.push(SpanConstraint {
                    span: placement.column.clone(),
                    min_sum: min_width,
                });
            }
        }

        constraints
    }

    /// Gather minimum size requirements from spanning children for rows.
    fn gather_row_constraints(&mut self, ctx: &mut LayoutCtx) -> Vec<SpanConstraint> {
        let mut constraints = Vec::new();

        for (i, placement) in self.placements.iter().enumerate() {
            if placement.spans_rows() {
                // Measure child's preferred height
                let min_height = if let Some(child) = self.children.get_mut(i) {
                    ctx.layout_child(child, BoxConstraints::unbounded(), true)
                        .height
                } else {
                    0.0
                };
                constraints.push(SpanConstraint {
                    span: placement.row.clone(),
                    min_sum: min_height,
                });
            }
        }

        constraints
    }

    /// Measure auto tracks by querying children's preferred sizes.
    ///
    /// For each Auto track, finds the maximum content size of children
    /// that are placed in that track (and don't span multiple tracks).
    fn measure_auto_tracks(
        &mut self,
        tracks: &[GridTrack],
        is_column: bool,
        ctx: &mut LayoutCtx,
    ) -> Vec<f32> {
        let mut auto_sizes = vec![0.0; tracks.len()];

        for (i, track) in tracks.iter().enumerate() {
            if matches!(track.size, GridTrackSize::Auto) {
                let mut max_content = 0.0f32;
                for (child_idx, placement) in self.placements.iter().enumerate() {
                    // Only measure children in this single track (not spanning)
                    let in_track = if is_column {
                        placement.column.contains(&i) && !placement.spans_columns()
                    } else {
                        placement.row.contains(&i) && !placement.spans_rows()
                    };
                    if in_track && let Some(child) = self.children.get_mut(child_idx) {
                        let size = ctx.layout_child(child, BoxConstraints::unbounded(), true);
                        max_content =
                            max_content.max(if is_column { size.width } else { size.height });
                    }
                }
                auto_sizes[i] = max_content;
            }
        }
        auto_sizes
    }

    /// Initial track sizing pass (before span constraints).
    fn initial_track_sizes(
        &self,
        tracks: &[GridTrack],
        available: f32,
        auto_sizes: &[f32],
    ) -> Vec<f32> {
        let mut sizes = vec![0.0; tracks.len()];
        let mut total_fixed = 0.0;
        let mut total_fraction = 0.0;

        // First pass: measure fixed, auto, and fraction totals
        for (i, track) in tracks.iter().enumerate() {
            match &track.size {
                GridTrackSize::Fixed(size) => {
                    sizes[i] = *size;
                    total_fixed += *size;
                }
                GridTrackSize::Fraction(fr) => {
                    total_fraction += *fr;
                }
                GridTrackSize::Auto => {
                    // Use pre-measured auto size
                    let auto_size = auto_sizes.get(i).copied().unwrap_or(0.0);
                    sizes[i] = auto_size;
                    total_fixed += auto_size;
                }
            }
        }

        // Second pass: distribute remaining space to fraction tracks
        let remaining = (available - total_fixed).max(0.0);
        if total_fraction > 0.0 {
            for (i, track) in tracks.iter().enumerate() {
                if let GridTrackSize::Fraction(fr) = &track.size {
                    sizes[i] = remaining * (*fr / total_fraction);
                }
            }
        }

        sizes
    }

    /// Resolve track sizes with span constraints.
    fn resolve_tracks_with_spans(
        &self,
        tracks: &[GridTrack],
        available: f32,
        span_constraints: &[SpanConstraint],
        auto_sizes: &[f32],
    ) -> Vec<f32> {
        let total_spacing = self.spacing * tracks.len().saturating_sub(1) as f32;
        let available = available - total_spacing;

        // Pass 1: Initial sizing (with auto sizes)
        let mut sizes = self.initial_track_sizes(tracks, available, auto_sizes);

        // Pass 2: Enforce span constraints
        for constraint in span_constraints {
            let current_sum: f32 = constraint
                .span
                .clone()
                .filter_map(|i| sizes.get(i).copied())
                .sum();

            if current_sum < constraint.min_sum {
                // Distribute deficit across spanned tracks proportionally
                let deficit = constraint.min_sum - current_sum;
                let span_len = constraint.span.len() as f32;
                for i in constraint.span.clone() {
                    if let Some(size) = sizes.get_mut(i) {
                        *size += deficit / span_len;
                    }
                }
            }
        }

        // Pass 3: Clamp to track min/max
        for (i, track) in tracks.iter().enumerate() {
            if let Some(size) = sizes.get_mut(i) {
                *size = size.clamp(track.min.unwrap_or(0.0), track.max.unwrap_or(f32::MAX));
            }
        }

        sizes
    }

    /// Compute bounds for a child given its placement.
    fn compute_child_bounds(&self, placement: &GridPlacement) -> Rect {
        let x = self.column_offset(placement.column.start);
        let y = self.row_offset(placement.row.start);
        let width = self.column_span_size(&placement.column);
        let height = self.row_span_size(&placement.row);

        Rect::from_xywh(x, y, width, height)
    }

    /// Get the x offset for a column.
    ///
    /// `col` comes from caller-supplied placements, so clamp instead of
    /// slicing: a placement referencing a column past the track list
    /// (e.g. `GridCell::at(v, 5, 0)` on a 2-column grid) must degrade
    /// to the end of the real tracks, not panic (audit J7a).
    fn column_offset(&self, col: usize) -> f32 {
        let col = col.min(self.column_sizes.len());
        self.column_sizes[..col].iter().sum::<f32>() + self.spacing * col as f32
    }

    /// Get the y offset for a row. Clamped like [`Self::column_offset`].
    fn row_offset(&self, row: usize) -> f32 {
        let row = row.min(self.row_sizes.len());
        self.row_sizes[..row].iter().sum::<f32>() + self.spacing * row as f32
    }

    /// Get the total width of a column span.
    fn column_span_size(&self, span: &Range<usize>) -> f32 {
        let size: f32 = span
            .clone()
            .filter_map(|i| self.column_sizes.get(i).copied())
            .sum();
        let spacing = self.spacing * span.len().saturating_sub(1) as f32;
        size + spacing
    }

    /// Get the total height of a row span.
    fn row_span_size(&self, span: &Range<usize>) -> f32 {
        let size: f32 = span
            .clone()
            .filter_map(|i| self.row_sizes.get(i).copied())
            .sum();
        let spacing = self.spacing * span.len().saturating_sub(1) as f32;
        size + spacing
    }

    // ========================================================================
    // Hit Testing
    // ========================================================================

    /// Hit-test the grid at the given position.
    ///
    /// The position should be in LOCAL coordinates (relative to grid origin).
    ///
    /// Returns what was hit, in priority order:
    /// 1. Column/row dividers
    /// 2. Widget content area
    /// 3. Empty cell
    ///
    /// Note: Widget resize handles are handled by GridItem directly via its
    /// single SE handle (the "handle is the hitbox" model).
    pub fn hit_test(&self, pos: Point) -> GridHitResult {
        // Position is already in local coordinates
        let local_pos = pos;

        // Check bounds
        if local_pos.x < 0.0
            || local_pos.y < 0.0
            || local_pos.x > self.bounds.width()
            || local_pos.y > self.bounds.height()
        {
            return GridHitResult::None;
        }

        // Priority 1: Column dividers
        if let Some(col_idx) = self.hit_column_divider(local_pos) {
            return GridHitResult::ColumnDivider { index: col_idx };
        }

        // Priority 2: Row dividers
        if let Some(row_idx) = self.hit_row_divider(local_pos) {
            return GridHitResult::RowDivider { index: row_idx };
        }

        // Priority 3: Widget content area (reverse z-order)
        // GridItem handles its own SE resize handle, so we use full bounds here.
        for (i, bounds) in self.child_bounds_cache.iter().enumerate().rev() {
            if bounds.contains(local_pos) {
                let widget_local =
                    Point::new(local_pos.x - bounds.origin.x, local_pos.y - bounds.origin.y);
                return GridHitResult::Widget {
                    index: i,
                    local_pos: widget_local,
                };
            }
        }

        // Priority 4: Empty cell
        if let Some((col, row)) = self.pos_to_cell(local_pos) {
            return GridHitResult::Empty { column: col, row };
        }

        GridHitResult::None
    }

    /// Check if position hits a column divider.
    fn hit_column_divider(&self, pos: Point) -> Option<usize> {
        if self.column_sizes.len() < 2 {
            return None;
        }

        let half_hit = Self::DIVIDER_HIT_SIZE / 2.0;
        let mut x = 0.0;

        for (i, &col_size) in self.column_sizes.iter().enumerate() {
            x += col_size;
            // Divider is between columns i and i+1
            if i < self.column_sizes.len() - 1 {
                let divider_x = x + self.spacing / 2.0;
                if (pos.x - divider_x).abs() < half_hit {
                    return Some(i);
                }
                x += self.spacing;
            }
        }

        None
    }

    /// Check if position hits a row divider.
    fn hit_row_divider(&self, pos: Point) -> Option<usize> {
        if self.row_sizes.len() < 2 {
            return None;
        }

        let half_hit = Self::DIVIDER_HIT_SIZE / 2.0;
        let mut y = 0.0;

        for (i, &row_size) in self.row_sizes.iter().enumerate() {
            y += row_size;
            // Divider is between rows i and i+1
            if i < self.row_sizes.len() - 1 {
                let divider_y = y + self.spacing / 2.0;
                if (pos.y - divider_y).abs() < half_hit {
                    return Some(i);
                }
                y += self.spacing;
            }
        }

        None
    }

    /// Convert a position to cell coordinates.
    fn pos_to_cell(&self, pos: Point) -> Option<(usize, usize)> {
        let col = self.x_to_column(pos.x)?;
        let row = self.y_to_row(pos.y)?;
        Some((col, row))
    }

    /// Convert x coordinate to column index.
    fn x_to_column(&self, x: f32) -> Option<usize> {
        let mut offset = 0.0;
        for (i, &size) in self.column_sizes.iter().enumerate() {
            if x < offset + size {
                return Some(i);
            }
            offset += size + self.spacing;
        }
        None
    }

    /// Convert y coordinate to row index.
    fn y_to_row(&self, y: f32) -> Option<usize> {
        let mut offset = 0.0;
        for (i, &size) in self.row_sizes.iter().enumerate() {
            if y < offset + size {
                return Some(i);
            }
            offset += size + self.spacing;
        }
        None
    }

    // ========================================================================
    // Drag Handling
    // ========================================================================

    /// Start a column resize drag.
    fn start_column_drag(&mut self, index: usize, start_x: f32) {
        self.drag_state = Some(DragState::ColumnResize {
            index,
            start_x,
            original_sizes: self.column_sizes.clone(),
        });
    }

    /// Start a row resize drag.
    fn start_row_drag(&mut self, index: usize, start_y: f32) {
        self.drag_state = Some(DragState::RowResize {
            index,
            start_y,
            original_sizes: self.row_sizes.clone(),
        });
    }

    // Note: Widget resize is now handled by GridItem directly.

    /// Handle drag move - updates preview state only.
    ///
    /// The x and y coordinates should be in LOCAL coordinates (relative to grid origin).
    fn handle_drag_move(&mut self, local_x: f32, local_y: f32) {
        let Some(ref drag_state) = self.drag_state else {
            return;
        };

        match drag_state {
            DragState::ColumnResize {
                index,
                start_x,
                original_sizes,
            } => {
                // local_x is already in local coordinates, start_x is also local
                let delta = local_x - start_x;
                let mut preview_sizes = original_sizes.clone();
                self.apply_column_resize(&mut preview_sizes, *index, delta);
                self.drag_preview.column_sizes = Some(preview_sizes);
            }
            DragState::RowResize {
                index,
                start_y,
                original_sizes,
            } => {
                // local_y is already in local coordinates, start_y is also local
                let delta = local_y - start_y;
                let mut preview_sizes = original_sizes.clone();
                self.apply_row_resize(&mut preview_sizes, *index, delta);
                self.drag_preview.row_sizes = Some(preview_sizes);
            }
        }
    }

    /// Apply column resize delta to sizes.
    fn apply_column_resize(&self, sizes: &mut [f32], index: usize, delta: f32) {
        // Resize column[index] and adjust column[index + 1]
        if index + 1 >= sizes.len() {
            return;
        }

        // Use per-track constraints, falling back to MIN_TRACK_SIZE
        let left_min = self
            .columns
            .get(index)
            .and_then(|t| t.min)
            .unwrap_or(Self::MIN_TRACK_SIZE);
        let left_max = self
            .columns
            .get(index)
            .and_then(|t| t.max)
            .unwrap_or(f32::MAX);
        let right_min = self
            .columns
            .get(index + 1)
            .and_then(|t| t.min)
            .unwrap_or(Self::MIN_TRACK_SIZE);
        let right_max = self
            .columns
            .get(index + 1)
            .and_then(|t| t.max)
            .unwrap_or(f32::MAX);

        let new_left = (sizes[index] + delta).clamp(left_min, left_max);
        let actual_delta = new_left - sizes[index];

        let new_right = (sizes[index + 1] - actual_delta).clamp(right_min, right_max);
        let final_delta = sizes[index + 1] - new_right;

        sizes[index] += final_delta;
        sizes[index + 1] -= final_delta;
    }

    /// Apply row resize delta to sizes.
    fn apply_row_resize(&self, sizes: &mut [f32], index: usize, delta: f32) {
        // Resize row[index] and adjust row[index + 1]
        if index + 1 >= sizes.len() {
            return;
        }

        // Use per-track constraints, falling back to MIN_TRACK_SIZE
        let top_min = self
            .rows
            .get(index)
            .and_then(|t| t.min)
            .unwrap_or(Self::MIN_TRACK_SIZE);
        let top_max = self.rows.get(index).and_then(|t| t.max).unwrap_or(f32::MAX);
        let bottom_min = self
            .rows
            .get(index + 1)
            .and_then(|t| t.min)
            .unwrap_or(Self::MIN_TRACK_SIZE);
        let bottom_max = self
            .rows
            .get(index + 1)
            .and_then(|t| t.max)
            .unwrap_or(f32::MAX);

        let new_top = (sizes[index] + delta).clamp(top_min, top_max);
        let actual_delta = new_top - sizes[index];

        let new_bottom = (sizes[index + 1] - actual_delta).clamp(bottom_min, bottom_max);
        let final_delta = sizes[index + 1] - new_bottom;

        sizes[index] += final_delta;
        sizes[index + 1] -= final_delta;
    }

    // Note: Widget resize is now handled by GridItem directly (SE handle only).
    // Grid no longer needs compute_widget_resize, validate_widget_placement, etc.

    /// Finalize the drag operation - apply preview to actual state.
    fn finalize_drag(&mut self) {
        let needs_layout = match &self.drag_state {
            Some(DragState::ColumnResize { .. }) => {
                if let Some(preview_sizes) = self.drag_preview.column_sizes.take() {
                    self.column_sizes = preview_sizes;
                    true
                } else {
                    false
                }
            }
            Some(DragState::RowResize { .. }) => {
                if let Some(preview_sizes) = self.drag_preview.row_sizes.take() {
                    self.row_sizes = preview_sizes;
                    true
                } else {
                    false
                }
            }
            None => false,
        };

        if needs_layout {
            self.needs_layout = true;
        }

        self.drag_state = None;
        self.drag_preview = DragPreview::default();
    }

    /// Cancel the drag operation without applying changes.
    fn cancel_drag(&mut self) {
        self.drag_state = None;
        self.drag_preview = DragPreview::default();
    }

    /// Handle drag-related input events.
    fn handle_drag_event(&mut self, event: &InputEvent, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseMoved { x, y, .. } => {
                // Convert screen coordinates to local for drag handling
                let local_x = *x - bounds.origin.x;
                let local_y = *y - bounds.origin.y;
                self.handle_drag_move(local_x, local_y);
                EventOutcome::handled()
            }
            InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: false,
                ..
            } => {
                self.finalize_drag();
                EventOutcome::release()
            }
            InputEvent::MouseLeft { .. } | InputEvent::WindowFocusLost { .. } => {
                self.cancel_drag();
                EventOutcome::release()
            }
            _ => EventOutcome::handled(),
        }
    }
}

impl Element for GridElement {
    fn element_id(&self) -> ElementId {
        self.id
    }

    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // `available`: when both axes are bounded (the old Exact/AtMost combos)
        // the grid fills the incoming max; an unbounded axis (the old
        // `Unconstrained` `_` arm) falls back to the last laid-out size.
        let available = if constraints.has_bounded_width() && constraints.has_bounded_height() {
            constraints.max
        } else {
            self.last_available
        };

        // Check if we need to recalculate
        let size_changed = available != self.last_available;

        if size_changed || self.column_sizes.is_empty() || self.needs_layout {
            // Clone tracks to avoid borrow conflicts during measurement
            let columns = self.columns.clone();
            let rows = self.rows.clone();

            // Measure auto tracks first
            let col_auto_sizes = self.measure_auto_tracks(&columns, true, ctx);
            let row_auto_sizes = self.measure_auto_tracks(&rows, false, ctx);

            // Gather span constraints (with child measurement)
            let col_constraints = self.gather_column_constraints(ctx);
            let row_constraints = self.gather_row_constraints(ctx);

            // Resolve track sizes with auto measurements
            self.column_sizes = self.resolve_tracks_with_spans(
                &self.columns,
                available.width,
                &col_constraints,
                &col_auto_sizes,
            );
            self.row_sizes = self.resolve_tracks_with_spans(
                &self.rows,
                available.height,
                &row_constraints,
                &row_auto_sizes,
            );

            self.last_available = available;
            self.needs_layout = false;
        }

        // Single pass: compute each child's LOCAL bounds from its placement,
        // cache them (folded in from the old `layout_children`), and lay the
        // child out at a tight box of that size (`BoxConstraints::tight`).
        // `ctx.layout_child` lays the child's whole subtree out, so the old
        // recursive `layout_children` walk is gone.
        for i in 0..self.placements.len() {
            let local_bounds = self.compute_child_bounds(&self.placements[i]);
            if i < self.child_bounds_cache.len() {
                self.child_bounds_cache[i] = local_bounds;
            }
            if let Some(child) = self.children.get_mut(i) {
                ctx.layout_child(child, BoxConstraints::tight(local_bounds.size), true);
            }
        }
        // Grid bounds for hit-testing (size only; local origin).
        self.bounds = Rect::new(Point::ZERO, available);

        constraints.constrain(available)
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        use kui::layout::Transform2D;
        // Render children using cached bounds with visibility culling
        for (i, child) in self.children.iter().enumerate() {
            let child_bounds = self
                .child_bounds_cache
                .get(i)
                .copied()
                .unwrap_or(Rect::ZERO);
            ctx.push_transform(Transform2D::from_translation(child_bounds.origin));
            child.render_culled(ctx, child_bounds.size);
            ctx.pop_transform();
        }
        self.retained.render(ctx);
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
        &self.child_bounds_cache
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Lifecycle for GridCellElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx) | self.child.prune_completed_removals(ctx)
    }
}

impl Lifecycle for GridElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        let mut pruned = self.retained.prune_completed(ctx);
        for child in &mut self.children {
            pruned |= child.prune_completed_removals(ctx);
        }
        if pruned {
            self.needs_layout = true;
        }
        pruned
    }
}

impl EventHandler for GridCellElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl EventHandler for GridElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Keyboard events are handled by container focus system
        if event.is_keyboard_event() {
            return EventOutcome::ignored();
        }

        // If dragging, handle drag events exclusively
        if self.drag_state.is_some() {
            return self.handle_drag_event(event, bounds);
        }

        // Handle mouse button press - check for resize interactions
        if let InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x,
            y,
            ..
        } = event
            && self.interactive
        {
            // Convert screen coordinates to local coordinates for hit testing
            let local_pos = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
            match self.hit_test(local_pos) {
                GridHitResult::ColumnDivider { index } => {
                    self.start_column_drag(index, local_pos.x);
                    return EventOutcome::capture_current(ctx);
                }
                GridHitResult::RowDivider { index } => {
                    self.start_row_drag(index, local_pos.y);
                    return EventOutcome::capture_current(ctx);
                }
                // Note: WidgetResizeHandle is no longer returned by hit_test() since
                // GridItem handles its own SE resize handle directly.
                GridHitResult::WidgetResizeHandle { .. } => {}
                GridHitResult::Widget { index, .. } => {
                    // Forward to child widget with absolute child bounds
                    if let Some(child) = self.children.get_mut(index) {
                        let local_child_bounds = self
                            .child_bounds_cache
                            .get(index)
                            .copied()
                            .unwrap_or(Rect::ZERO);
                        // Convert local child bounds to absolute for the child
                        let absolute_child_bounds = Rect::new(
                            Point::new(
                                bounds.origin.x + local_child_bounds.origin.x,
                                bounds.origin.y + local_child_bounds.origin.y,
                            ),
                            local_child_bounds.size,
                        );
                        return child.on_event(event, ctx, absolute_child_bounds);
                    }
                }
                _ => {}
            }
        }

        // Convert screen coords to local for hit testing against local child bounds
        let local_pos = match event {
            InputEvent::MouseMoved { x, y, .. } | InputEvent::MouseButton { x, y, .. } => {
                Some(Point::new(*x - bounds.origin.x, *y - bounds.origin.y))
            }
            _ => None,
        };

        // Route positional events to children (reverse z-order)
        for (i, child) in self.children.iter_mut().enumerate().rev() {
            let local_child_bounds = self
                .child_bounds_cache
                .get(i)
                .copied()
                .unwrap_or(Rect::ZERO);

            // Check if event is within LOCAL child bounds using LOCAL coords
            let in_bounds = match event {
                InputEvent::MouseMoved { .. } | InputEvent::MouseButton { .. } => local_pos
                    .map(|lp| local_child_bounds.contains(lp))
                    .unwrap_or(false),
                _ => true,
            };

            if in_bounds {
                // Pass ABSOLUTE bounds to child for its event handling
                let absolute_child_bounds = Rect::new(
                    Point::new(
                        bounds.origin.x + local_child_bounds.origin.x,
                        bounds.origin.y + local_child_bounds.origin.y,
                    ),
                    local_child_bounds.size,
                );
                let result = child.on_event(event, ctx, absolute_child_bounds);
                if result.is_handled() {
                    return result;
                }
            }
        }

        EventOutcome::ignored()
    }
}
#[cfg(test)]
mod tests;
