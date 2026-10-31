//! [`VirtualGrid`] — a 2D-virtualized freeform-cell viewport.
//!
//! A viewport that virtualizes a grid of freeform cells addressed by
//! `(row, col)`. Only cells inside the visible window (plus a configurable
//! pixel cache margin) are realized: built, mounted, laid out, and rendered.
//! Cells that scroll out of range are unmounted. Per-axis sizing is delegated
//! to [`AxisExtents`] (uniform / source-backed / estimate-then-measure), one
//! instance per axis.
//!
//! Two axes, freeform `(row, col)` addressing, and a sparse [`CellVicinity`]
//! → slot map. Cells use the reconciler-driven mount/unmount mechanism (deep-mount
//! via [`Reconciler::mount_tree`] using a retained [`MountContext`],
//! deep-unmount via [`Reconciler::unmount_trees_with_cleanup`]).
//!
//! # Scope
//!
//! `VirtualGrid` intentionally models one generic scrolling viewport, not
//! frozen or pinned table bands. [`kui-table`](https://docs.rs/kui-table)
//! composes synchronized grids to provide frozen columns while keeping that
//! policy out of this reusable primitive. Cells leaving the cache window are
//! reconciler-unmounted; keep-alive pooling is not part of this API.
//!
//! Visible draggable scrollbars and configurable kinetic motion are built in.

use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::{Mutex, RwLock};

use crate::animation::{AnimationChannel, AnimationPolicy, AnimationSpec};
use crate::component::{
    Accessible, AnyView, BuildContext, Element, ElementNode, EventHandler, EventOutcome, LayoutCtx,
    Lifecycle, PointerGestureEvent, PointerSignalEvent, RebuildOutcome, ScrollReveal, View,
};
use crate::frame::{Activity, ControlFlow, Lane};
use crate::input::{Key, KeyboardEvent, NamedKey, ScrollInput};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, Point, Rect, Size, Transform2D};
use crate::lifecycle::{LifecycleContext, MountContext, RuntimeContext};
use crate::reactive::DirtyRegistry;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::scheduler::FrameRegistration;
use crate::state::StateStorage;

use super::super::scroll_physics::{MomentumState, ScrollPhysics};
use super::super::scroll_view::ScrollDirection;
use super::super::scroll_view::config::scrollbar_rest_opacity;
use super::super::scroll_view::scrollbar::{
    ScrollbarAxisMetrics, ScrollbarElement, ScrollbarOrientation, ScrollbarPendingAction,
    ScrollbarShared,
};
use super::super::scroll_view::{
    SCROLLBAR_EXPAND_OUT, SCROLLBAR_FADE_IN, SCROLLBAR_FADE_OUT, SCROLLBAR_IDLE_DELAY,
    ScrollbarStyle, ScrollbarVisibility,
};
use super::diagnostics::GridDiagnostics;
use super::{
    AxisExtentSnapshot, AxisExtents, AxisGeometryError, AxisMeasurement, AxisPosition, AxisRange,
    AxisWindow, AxisWindowRequest, CellRange, GridCell, GridCellIdentity, GridChangeSet,
    GridContentUpdate, GridIdentityError, GridPosition, GridWindow, TableIndex,
    calculate_grid_window,
};
use crate::animation::AnimatedField;

/// Default cache margin (px) realized beyond each viewport edge.
const DEFAULT_CACHE_MARGIN: f32 = 200.0;

/// Address of a cell within the grid, handed to the cell builder.
///
/// A small value type so the builder signature stays object-safe and the
/// realized-cell map can key on it directly. Extends naturally to carry more
/// context (e.g. a pinned-band flag) without changing the builder shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellVicinity {
    /// Row index (0-based).
    pub row: TableIndex,
    /// Column index (0-based).
    pub col: TableIndex,
}

impl CellVicinity {
    /// Construct a cell address.
    #[inline]
    #[must_use]
    pub const fn new(row: TableIndex, col: TableIndex) -> Self {
        Self { row, col }
    }

    /// Construct a cell address from primitive logical indices.
    #[inline]
    #[must_use]
    pub const fn from_u64(row: u64, col: u64) -> Self {
        Self::new(TableIndex::new(row), TableIndex::new(col))
    }
}

/// Boxed, object-safe cell builder. Maps a [`CellVicinity`] to optional cell
/// content; `None` means the cell is empty (no element realized there).
///
/// A shared `Fn(...)` builder with an `Option` return, so a sparse grid can
/// leave individual cells blank.
pub type CellBuilder = Arc<dyn Fn(CellVicinity) -> Option<GridCell> + Send + Sync>;

/// Legal anchored position plus bounded viewport-local rubber-band displacement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridViewportState {
    pub position: GridPosition,
    pub local_displacement: Point,
}

impl GridViewportState {
    pub const START: Self = Self {
        position: GridPosition::START,
        local_displacement: Point::ZERO,
    };
}

struct AxisBoundsCache {
    snapshot: Option<AxisExtentSnapshot>,
    anchor: AxisPosition,
    displacement_bits: u32,
    geometry: FxHashMap<TableIndex, (f32, f32)>,
}

impl Default for AxisBoundsCache {
    fn default() -> Self {
        Self {
            snapshot: None,
            anchor: AxisPosition::START,
            displacement_bits: 0.0_f32.to_bits(),
            geometry: FxHashMap::default(),
        }
    }
}

impl AxisBoundsCache {
    fn prepare(&mut self, snapshot: &AxisExtentSnapshot, anchor: AxisPosition, displacement: f32) {
        let same_snapshot = self
            .snapshot
            .as_ref()
            .is_some_and(|current| current.same_state(snapshot));
        if !same_snapshot
            || self.anchor != anchor
            || self.displacement_bits != displacement.to_bits()
        {
            self.geometry.clear();
            self.snapshot = Some(snapshot.clone());
            self.anchor = anchor;
            self.displacement_bits = displacement.to_bits();
        }
    }

    fn geometry(
        &mut self,
        snapshot: &AxisExtentSnapshot,
        index: TableIndex,
        displacement: f32,
    ) -> Option<(f32, f32)> {
        if let Some(geometry) = self.geometry.get(&index).copied() {
            return Some(geometry);
        }
        let origin = snapshot.relative_offset(self.anchor, index).ok()? - f64::from(displacement);
        let extent = snapshot.extent_at(index).ok()?;
        let geometry = (checked_local_f32(origin)?, checked_local_f32(extent)?);
        self.geometry.insert(index, geometry);
        Some(geometry)
    }
}

/// Exact, stamped window prepared against immutable metric snapshots.
#[derive(Clone)]
pub struct PreparedGridViewport {
    pub rows: AxisExtentSnapshot,
    pub columns: AxisExtentSnapshot,
    pub position: GridPosition,
    pub viewport: Size,
    pub window: GridWindow,
    row_request: AxisWindowRequest,
    column_request: AxisWindowRequest,
}

/// Opaque, fully validated axis-owner replacement for one retained grid.
///
/// Construction performs every fallible provider/window query. Adoption then
/// checks only that the retained grid has not changed since preflight and
/// commits the complete owner/snapshot/position bundle without consulting a
/// provider again.
pub struct PreparedGridAxisAdoption {
    owner_id: ElementId,
    rows: AxisExtents,
    columns: AxisExtents,
    prepared: PreparedGridViewport,
    viewport_state: GridViewportState,
    expected_rows: AxisExtentSnapshot,
    expected_columns: AxisExtentSnapshot,
    expected_viewport_state: GridViewportState,
}

impl PreparedGridAxisAdoption {
    #[must_use]
    pub const fn viewport(&self) -> &PreparedGridViewport {
        &self.prepared
    }
}

/// Immutable one-axis projection of an already prepared grid viewport.
#[derive(Clone)]
pub struct PreparedAxisViewport {
    pub metrics: AxisExtentSnapshot,
    pub position: AxisPosition,
    pub viewport_extent: f64,
    pub window: AxisWindow,
}

impl PreparedGridViewport {
    /// Project the exact stamped row request and its prepared window tiers.
    #[must_use]
    pub fn row_axis(&self) -> PreparedAxisViewport {
        PreparedAxisViewport {
            metrics: self.rows.clone(),
            position: self.position.rows,
            viewport_extent: self.row_request.viewport_extent,
            window: AxisWindow {
                visible: self.window.visible.rows,
                overscan: self.window.overscan.rows,
                predicted: self.window.predicted.rows,
                lineage: self.window.row_lineage,
                version: self.window.row_version,
            },
        }
    }

    /// Project the exact stamped column request and its prepared window tiers.
    #[must_use]
    pub fn column_axis(&self) -> PreparedAxisViewport {
        PreparedAxisViewport {
            metrics: self.columns.clone(),
            position: self.position.columns,
            viewport_extent: self.column_request.viewport_extent,
            window: AxisWindow {
                visible: self.window.visible.columns,
                overscan: self.window.overscan.columns,
                predicted: self.window.predicted.columns,
                lineage: self.window.column_lineage,
                version: self.window.column_version,
            },
        }
    }

    /// Recalculate this immutable viewport with an exact bounded predictive
    /// reach beyond overscan.
    ///
    /// The supplied values are pixel distances. Validation and window
    /// calculation remain snapshot-owned; callers never materialize logical
    /// indices to extend a future window.
    pub fn with_prediction(
        mut self,
        prediction: super::GridWindowPrediction,
    ) -> Result<Self, AxisGeometryError> {
        if self.row_request.predicted_before == prediction.rows.before
            && self.row_request.predicted_after == prediction.rows.after
            && self.column_request.predicted_before == prediction.columns.before
            && self.column_request.predicted_after == prediction.columns.after
        {
            return Ok(self);
        }
        self.row_request.predicted_before = prediction.rows.before;
        self.row_request.predicted_after = prediction.rows.after;
        self.column_request.predicted_before = prediction.columns.before;
        self.column_request.predicted_after = prediction.columns.after;
        self.window = calculate_grid_window(
            &self.rows,
            &self.columns,
            self.row_request,
            self.column_request,
        )?;
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RevealAlignment {
    Nearest,
    Start,
    Center,
    End,
}

/// Selects who publishes natural row measurements and owns anchor correction.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RowMeasurementOwnership {
    /// The standalone grid publishes its own measured row metrics.
    #[default]
    Grid,
    /// A compound parent folds reports from multiple grids, publishes once,
    /// then adopts the resulting snapshot into every child.
    Parent,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RealizedGridCellSnapshot {
    pub row: TableIndex,
    pub col: TableIndex,
    pub element_id: ElementId,
    pub identity_label: String,
}

/// A 2D-virtualized freeform-cell viewport.
///
/// Holds a per-axis [`AxisExtents`] for rows and columns and a freeform
/// [`CellBuilder`]. Fills the constraints it is given (it is a viewport) and
/// scrolls in both axes via wheel / trackpad.
///
/// # Example
///
/// ```ignore
/// use kui::composites::{AxisExtents, CellVicinity, GridCell, TableIndex, VirtualGrid};
/// use kui::component::primitives::TextView;
/// use kui::component::AnyView;
///
/// VirtualGrid::new(
///     AxisExtents::uniform(TableIndex::new(1_000), 24.0).unwrap(), // rows
///     AxisExtents::uniform(TableIndex::new(4), 120.0).unwrap(),    // cols
///     |cell: CellVicinity| {
///         Some(GridCell::coordinate(
///             cell,
///             Box::new(TextView::new(format!("r{}c{}", cell.row, cell.col))) as Box<dyn AnyView>,
///         ))
///     },
/// )
/// ```
#[derive(Clone)]
pub struct VirtualGrid {
    rows: AxisExtents,
    cols: AxisExtents,
    builder: CellBuilder,
    cache_margin: f32,
    realization_budget: super::RealizationBudget,
    content_update: GridContentUpdate,
    initial_position: GridPosition,
    /// Momentum / inertia physics configuration.
    physics: ScrollPhysics,
    /// Whether this grid owns direct scroll/reveal input. Compound frozen
    /// mirrors disable this while leaving their realized cell descendants
    /// interactive.
    scroll_input_enabled: bool,
    /// Scrollbar rendering policy.
    scrollbar_visibility: ScrollbarVisibility,
    row_measurement_ownership: RowMeasurementOwnership,
}

impl VirtualGrid {
    /// Create a grid from per-axis extents and a freeform cell builder.
    ///
    /// `builder` maps each `(row, col)` to optional content; returning `None`
    /// leaves that cell blank.
    pub fn new<F>(rows: AxisExtents, cols: AxisExtents, builder: F) -> Self
    where
        F: Fn(CellVicinity) -> Option<GridCell> + Send + Sync + 'static,
    {
        Self {
            rows,
            cols,
            builder: Arc::new(builder),
            cache_margin: DEFAULT_CACHE_MARGIN,
            realization_budget: super::RealizationBudget::default(),
            content_update: GridContentUpdate::initial(),
            initial_position: GridPosition::START,
            physics: ScrollPhysics::default(),
            scroll_input_enabled: true,
            scrollbar_visibility: ScrollbarVisibility::Auto,
            row_measurement_ownership: RowMeasurementOwnership::Grid,
        }
    }

    /// Override the cache margin (px) realized beyond each viewport edge.
    /// Defaults to [`DEFAULT_CACHE_MARGIN`]. Negative values clamp to zero.
    #[must_use]
    pub fn cache_margin(mut self, margin: f32) -> Self {
        self.cache_margin = margin.max(0.0);
        self
    }

    /// Set the per-frame authorization for exact bounded realization work.
    /// This does not limit logical row or column indices.
    #[must_use]
    pub fn realization_budget(mut self, budget: super::RealizationBudget) -> Self {
        self.realization_budget = budget;
        self
    }

    #[must_use]
    /// Supply the latest monotonic source revision and its bounded changes.
    pub fn content_update(mut self, update: GridContentUpdate) -> Self {
        self.content_update = update;
        self
    }

    #[must_use]
    /// Set the logical anchor used before the first retained layout.
    pub fn initial_position(mut self, position: GridPosition) -> Self {
        self.initial_position = position;
        self
    }

    /// Replace the full [`ScrollPhysics`] configuration for this grid.
    ///
    /// Use [`ScrollPhysics::disabled`] for direct motion with no kinetic tail,
    /// or customize the default friction, velocity cap, and source-specific
    /// behavior.
    #[must_use]
    pub fn physics(mut self, physics: ScrollPhysics) -> Self {
        self.physics = physics;
        self
    }

    /// Enable or disable this grid as a direct scrolling/reveal owner.
    ///
    /// Disabling the owner does not suppress descendant hit testing, so a
    /// frozen compound segment can keep cell actions while all motion remains
    /// authoritative in its scrolling peer.
    #[must_use]
    pub fn scroll_input_enabled(mut self, enabled: bool) -> Self {
        self.scroll_input_enabled = enabled;
        self
    }

    /// Set the scrollbar rendering policy.
    ///
    /// - [`ScrollbarVisibility::Hidden`] — no scrollbar is ever rendered.
    /// - [`ScrollbarVisibility::Auto`] (default) — a scrollbar appears when content overflows
    ///   the viewport and fades out after 700 ms of idle.
    /// - [`ScrollbarVisibility::Always`] — the scrollbar is always shown.
    #[must_use]
    pub fn scrollbar_visibility(mut self, v: ScrollbarVisibility) -> Self {
        self.scrollbar_visibility = v;
        self
    }

    /// Choose whether this grid or its compound parent publishes measured rows.
    #[must_use]
    pub fn row_measurement_ownership(mut self, ownership: RowMeasurementOwnership) -> Self {
        self.row_measurement_ownership = ownership;
        self
    }
}

impl View for VirtualGrid {
    type Element = VirtualGridElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let row_snapshot = self.rows.snapshot();
        let column_snapshot = self.cols.snapshot();
        let position = GridPosition {
            rows: row_snapshot
                .normalize(self.initial_position.rows)
                .unwrap_or(AxisPosition::START),
            columns: column_snapshot
                .normalize(self.initial_position.columns)
                .unwrap_or(AxisPosition::START),
        };
        VirtualGridElement {
            id,
            rows: self.rows.clone(),
            cols: self.cols.clone(),
            row_snapshot,
            column_snapshot,
            builder: Arc::clone(&self.builder),
            cache_margin: self.cache_margin,
            realization_budget: self.realization_budget,
            content_update: self.content_update.clone(),
            pending_content_update: Some(self.content_update.clone()),
            physics: self.physics,
            scroll_input_enabled: self.scroll_input_enabled,
            children: Vec::new(),
            child_bounds: Vec::new(),
            cell_to_slot: FxHashMap::default(),
            slot_to_cell: Vec::new(),
            row_bounds_cache: AxisBoundsCache::default(),
            column_bounds_cache: AxisBoundsCache::default(),
            identity_to_slot: FxHashMap::default(),
            slot_to_identity: Vec::new(),
            realized_window: None,
            recycle_scratch: Vec::new(),
            row_measure_scratch: FxHashMap::default(),
            cells_pending_measure: FxHashSet::default(),
            pending_row_measurements: Vec::new(),
            row_measurement_ownership: self.row_measurement_ownership,
            slot_measures_column_intrinsic: Vec::new(),
            column_intrinsic_cell_count: 0,
            column_intrinsic_scratch: FxHashMap::default(),
            pending_column_intrinsic_measurements: Vec::new(),
            viewport_state: GridViewportState {
                position,
                local_displacement: Point::ZERO,
            },
            prepared_viewport: None,
            realization_blocked: None,
            realization_suspended: false,
            pinned_identities: FxHashSet::default(),
            viewport: Size::ZERO,
            last_layout_bounded_width: false,
            last_layout_bounded_height: false,
            momentum: MomentumState::new(self.physics),
            precise_delta_bank: crate::input::PreciseDeltaBank::default(),
            momentum_ticker: None,
            v_scrollbar_id: ElementId::new(),
            h_scrollbar_id: ElementId::new(),
            v_scrollbar_slot: None,
            h_scrollbar_slot: None,
            scrollbar_visibility: self.scrollbar_visibility,
            scrollbar_shared: Arc::new(Mutex::new(ScrollbarShared {
                layout_owner_id: Some(id),
                visibility: self.scrollbar_visibility,
                opacity: scrollbar_rest_opacity(self.scrollbar_visibility),
                style: ScrollbarStyle::default(),
                ..ScrollbarShared::default()
            })),
            scrollbar_drag: None,
            scrollbar_opacity: AnimatedField::new(scrollbar_rest_opacity(
                self.scrollbar_visibility,
            )),
            scrollbar_strip_thickness: AnimatedField::new(ScrollbarStyle::default().thickness),
            scrollbar_track_alpha: AnimatedField::new(0.0),
            scrollbar_idle_handle: None,
            scrollbar_style: ScrollbarStyle::default(),
            current_animation_policy: AnimationPolicy::default(),
            last_frame_time: ctx.animation_time(),
            mount_ctx: None,
            state_storage: ctx.state_storage().cloned(),
            dirty_registry: ctx.dirty_registry().cloned(),
            redraw_signal: ctx.redraw_signal().cloned(),
            diagnostics: GridDiagnostics::default(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        // Always adopt the incoming extents / builder / config so the next
        // realization uses the current closure. A newer content revision
        // reconciles the declared changed ranges into retained cells below.
        let content_changed = self.content_update.revision > element.content_update.revision;
        element.rows = self.rows.clone();
        element.cols = self.cols.clone();
        element.set_row_measurement_ownership(self.row_measurement_ownership);
        let incoming_rows = element.rows.snapshot();
        if self.row_measurement_ownership == RowMeasurementOwnership::Grid
            || incoming_rows.lineage() != element.row_snapshot.lineage()
        {
            element.row_snapshot = incoming_rows;
        }
        element.column_snapshot = element.cols.snapshot();
        element.builder = Arc::clone(&self.builder);
        element.cache_margin = self.cache_margin;
        element.realization_budget = self.realization_budget;
        // A declarative rebuild may replace snapshot state or window policy
        // even when lineage versions happen to compare equal. Prepared bundles
        // are single-adoption geometry transactions, never rebuild-spanning
        // caches.
        element.prepared_viewport = None;
        element.set_physics(self.physics);
        element.set_scroll_input_enabled(self.scroll_input_enabled);

        // Extents can shrink during a data/filter refresh. Re-clamp every axis
        // for which the last authoritative layout supplied a finite viewport
        // before re-windowing, otherwise `visible_range` realizes the final
        // cells at a stale, far-negative viewport position until a later
        // layout. Preserve offsets on axes whose last pass was an unbounded
        // natural-size probe; those probes intentionally have no authority to
        // snap a live offset to zero.
        let clamped = element.clamp_position_to_viewport();
        element.cancel_momentum_after_edge_clamp(clamped);
        if clamped {
            element.sync_scrollbar_metrics();
        }
        let mut topology_changed = false;
        topology_changed |= element.set_scrollbar_visibility(self.scrollbar_visibility, ctx);
        element.state_storage = ctx.state_storage().cloned();
        element.dirty_registry = ctx.dirty_registry().cloned();
        element.redraw_signal = ctx.redraw_signal().cloned();

        if content_changed {
            element.accumulate_content_update(self.content_update.clone());
            topology_changed |= matches!(
                element.reconcile_content_update(ctx),
                RebuildOutcome::StructureChanged
            );
        } else {
            // Re-window against the (possibly new) extents so the next frame
            // paints while preserving retained cells and their hot subtrees.
            topology_changed |= element.update_visible_range(ctx);
        }
        if topology_changed {
            RebuildOutcome::StructureChanged
        } else {
            // Extents, builder/configuration and layout-time state support were
            // all refreshed even when the realized child topology stayed
            // stable. This is content/geometry work, never a reason to evict
            // topology-keyed caches.
            RebuildOutcome::ContentChanged
        }
    }
}

/// Reuse the scroll-offset value type from the scroll-view composite so the
/// two viewports share one offset vocabulary.
use super::super::scroll_view::ScrollOffset;

/// Element backing [`VirtualGrid`].
pub struct VirtualGridElement {
    /// Stable element id.
    id: ElementId,
    /// Row extents (vertical axis).
    rows: AxisExtents,
    /// Column extents (horizontal axis).
    cols: AxisExtents,
    /// Immutable row metrics adopted for the current transaction.
    row_snapshot: AxisExtentSnapshot,
    /// Immutable column metrics adopted for the current transaction.
    column_snapshot: AxisExtentSnapshot,
    /// Freeform cell builder.
    builder: CellBuilder,
    /// Cache margin (px) realized beyond each viewport edge.
    cache_margin: f32,
    /// Exact per-frame resource authorization shared with compound owners.
    realization_budget: super::RealizationBudget,
    /// Latest accepted source revision and bounded changed ranges.
    content_update: GridContentUpdate,
    /// Direct retained update waiting for a state-aware reconcile pass.
    pending_content_update: Option<GridContentUpdate>,
    /// Current momentum / inertia physics configuration. Mirrored from the
    /// `VirtualGrid` builder on every rebuild via
    /// [`MomentumState::set_physics`].
    physics: ScrollPhysics,
    scroll_input_enabled: bool,
    /// Realized children: cell slots `[0, slot_to_cell.len())` followed by
    /// optional scrollbar slots appended after cell slots (stored as
    /// `ElementNode`s for `children()`).
    children: Vec<ElementNode>,
    /// LOCAL (viewport-relative) bounds for each child, parallel to
    /// `children` — the grid's `cached_child_bounds`.
    child_bounds: Vec<Rect>,
    /// Maps a realized cell address to its slot in `cells`.
    cell_to_slot: FxHashMap<CellVicinity, usize>,
    /// Maps a slot in `cells` back to its cell address.
    slot_to_cell: Vec<CellVicinity>,
    /// Exact geometry cached once per distinct realized row and anchor.
    row_bounds_cache: AxisBoundsCache,
    /// Exact geometry cached once per distinct realized column and anchor.
    column_bounds_cache: AxisBoundsCache,
    /// Stable identity lookup independent of current coordinate.
    identity_to_slot: FxHashMap<GridCellIdentity, usize>,
    /// Identity parallel to the cell slots.
    slot_to_identity: Vec<GridCellIdentity>,
    /// Last non-degenerate row/column window whose cells were probed. This
    /// includes blank (`CellBuilder -> None`) addresses, not just realized
    /// nodes, so an unchanged layout does not call the builder again.
    realized_window: Option<GridWindow>,
    /// Removed-cell batch retained across window shifts. The reconciler needs
    /// all removed nodes in one iterator so observable cleanup flushes once;
    /// retaining the Vec avoids rebuilding that temporary batch every frame.
    recycle_scratch: Vec<ElementNode>,
    /// Retained per-row maxima used while resolving estimated row heights.
    /// A row may have several realized columns, so committing the first cell's
    /// measurement would make slot order decide geometry. The map is cleared
    /// and reused across layouts to keep the steady-state path allocation-free.
    row_measure_scratch: FxHashMap<TableIndex, PendingRowMeasurement>,
    /// Realized cells whose natural height has not yet contributed to their
    /// row. Entries live only until the next layout; retained capacity keeps
    /// horizontal window shifts allocation-free after warm-up.
    cells_pending_measure: FxHashSet<CellVicinity>,
    /// Bounded measurements published during the latest layout pass.
    pending_row_measurements: Vec<AxisMeasurement>,
    /// Explicit owner of row-metric publication and anchor correction.
    row_measurement_ownership: RowMeasurementOwnership,
    /// Intrinsic-report opt-in parallel to every retained cell slot.
    slot_measures_column_intrinsic: Vec<bool>,
    /// Number of `true` entries in `slot_measures_column_intrinsic`, allowing
    /// ordinary grids to skip the intrinsic collection pass entirely.
    column_intrinsic_cell_count: usize,
    /// Retained per-column maxima for one bounded realized layout.
    column_intrinsic_scratch: FxHashMap<TableIndex, f32>,
    /// Sorted intrinsic reports from the latest layout, drained by the parent.
    pending_column_intrinsic_measurements: Vec<AxisMeasurement>,
    /// Legal logical anchor and separate bounded local rubber-band displacement.
    viewport_state: GridViewportState,
    /// Exact viewport bundle adopted for the next recycler pass.
    prepared_viewport: Option<PreparedGridViewport>,
    /// Fail-closed state retained until a later exact preflight succeeds.
    realization_blocked: Option<AxisGeometryError>,
    /// Whether retained descendants are hidden until a non-degenerate,
    /// authorized window is adopted. Compound owners use this without
    /// duplicating their typed error surface on each child grid.
    realization_suspended: bool,
    /// Stable identities retained outside the normal realized window.
    pinned_identities: FxHashSet<GridCellIdentity>,
    /// Viewport size (resolved from the incoming constraints each layout).
    viewport: Size,
    /// Whether the most recent layout supplied a finite width. Rebuild-time
    /// extent changes may clamp only axes whose last viewport was
    /// authoritative; an unbounded natural-size probe must preserve a live
    /// scroll offset until the parent's bounded restretch pass.
    last_layout_bounded_width: bool,
    /// Vertical counterpart of [`Self::last_layout_bounded_width`].
    last_layout_bounded_height: bool,
    /// Residual bank for sub-threshold precise deltas (audit C-076):
    /// slow trackpad scrolls integrate instead of being discarded.
    precise_delta_bank: crate::input::PreciseDeltaBank,
    /// Momentum / inertia state machine. Feeds from `apply_scroll` via
    /// `note_scroll` and drives per-frame offset updates via
    /// `take_offset_updates` consumed in `layout`.
    momentum: MomentumState,
    /// Layout-lane registration that attributes layout to this grid while
    /// momentum is active, avoiding the scheduler's coarse full-tree
    /// fallback. Created by the first momentum run after mount, paused
    /// between runs, dropped in `on_unmount`.
    momentum_ticker: Option<FrameRegistration>,
    /// Persistent identity reused whenever the vertical scrollbar node is
    /// mounted again. A sizing probe must not invalidate a live drag holder.
    v_scrollbar_id: ElementId,
    /// Horizontal counterpart of [`Self::v_scrollbar_id`].
    h_scrollbar_id: ElementId,
    /// Slot index in `children` for the vertical scrollbar element, if mounted.
    /// Always `>= slot_to_cell.len()` — never recycled by `recycle_out_of_range`.
    v_scrollbar_slot: Option<usize>,
    /// Slot index in `children` for the horizontal scrollbar element, if mounted.
    h_scrollbar_slot: Option<usize>,
    /// Scrollbar rendering policy mirrored from the owning [`VirtualGrid`].
    scrollbar_visibility: ScrollbarVisibility,
    /// State co-owned with scrollbar children.
    scrollbar_shared: Arc<Mutex<ScrollbarShared>>,
    /// Axis of the scrollbar thumb drag in progress. `BeginDrag`, or a
    /// `SetFraction` that enters a drag, sets it; `EndDrag` and
    /// `suspend_realization` clear it. `scrollbar_shared.drag_axis` mirrors
    /// it while that axis's bar is mounted: removing the bar releases the
    /// mirror, and a bar restored before the drag ends takes it back. The
    /// input guards read this field, not the mirror, so a drag whose bar is
    /// gone keeps swallowing wheel, momentum, key and reveal input until its
    /// `EndDrag`, as a scroll view's activity does.
    scrollbar_drag: Option<Axis>,
    /// Scrollbar fade opacity animator.
    scrollbar_opacity: AnimatedField<f32>,
    /// Animated painted-strip thickness. The interactive slot stays fixed at
    /// the expanded width, so this is paint-only.
    scrollbar_strip_thickness: AnimatedField<f32>,
    /// Track-fill alpha multiplier in 0..=1.
    scrollbar_track_alpha: AnimatedField<f32>,
    /// Layout-lane deadline registration that fires after 700 ms of idle to
    /// start the fade-out.
    scrollbar_idle_handle: Option<FrameRegistration>,
    /// Visual style for the scrollbar.
    scrollbar_style: ScrollbarStyle,
    /// Most recently observed [`AnimationPolicy`] from the environment.
    /// Refreshed at the top of every [`Element::layout`] pass so that
    /// fade/tick helpers outside layout see a coherent snapshot.
    current_animation_policy: AnimationPolicy,
    /// Best-known animation-frame time, refreshed by layout and input. Used
    /// to debounce the Auto scrollbar fade without sampling wall-clock time.
    last_frame_time: Instant,
    /// Mount context retained while live (`Some` between `on_mount` and
    /// `on_unmount`). Cells are built on demand by `update_visible_range` from
    /// BOTH `View::rebuild` and `Element::layout` (a scroll drives the layout
    /// path), long after the reconciler's mount walk passed, so the element
    /// deep-mounts them itself via [`Reconciler::mount_tree`] with this context.
    mount_ctx: Option<MountContext>,
    /// State plumbing captured at build/rebuild so the layout-time cell builder
    /// can construct a [`BuildContext::with_state_support`] — interactive cells
    /// (Button, Checkbox, …) require it (ADR-008 fail-fast).
    state_storage: Option<Arc<RwLock<StateStorage>>>,
    dirty_registry: Option<Arc<DirtyRegistry>>,
    redraw_signal: Option<crate::scheduler::RedrawSignal>,
    diagnostics: GridDiagnostics,
}

#[derive(Debug, Clone, Copy)]
struct PendingRowMeasurement {
    max_height: f32,
}

type DesiredGridContentCell = (
    CellVicinity,
    GridCellIdentity,
    Option<Box<dyn AnyView>>,
    bool,
);

type DesiredGridContentCandidate = (GridCellIdentity, Option<Box<dyn AnyView>>, bool);

struct AxisDisplacementQuery<'a> {
    snapshot: &'a AxisExtentSnapshot,
    position: AxisPosition,
    local_displacement: f32,
    displacement: f32,
    viewport_extent: f32,
    viewport_is_bounded: bool,
    allows_overscroll: bool,
    overscroll_cap: f32,
}

fn checked_local_f32(value: f64) -> Option<f32> {
    (value.is_finite() && value >= f64::from(f32::MIN) && value <= f64::from(f32::MAX))
        .then_some(value as f32)
}

fn cell_range_contains(outer: CellRange, inner: CellRange) -> bool {
    outer.rows.start() <= inner.rows.start()
        && inner.rows.end_exclusive() <= outer.rows.end_exclusive()
        && outer.columns.start() <= inner.columns.start()
        && inner.columns.end_exclusive() <= outer.columns.end_exclusive()
}

fn snapshot_extent_f32(snapshot: &AxisExtentSnapshot, index: TableIndex) -> Option<f32> {
    checked_local_f32(snapshot.extent_at(index).ok()?)
}

fn estimated_total_f32(axis: &AxisExtents) -> f32 {
    match axis.snapshot().estimated_total() {
        Ok(total) => checked_local_f32(total).unwrap_or(f32::MAX),
        Err(_) => f32::MAX,
    }
}

fn reveal_axis(
    snapshot: &AxisExtentSnapshot,
    current: AxisPosition,
    index: TableIndex,
    viewport_extent: f32,
    alignment: RevealAlignment,
) -> Result<AxisPosition, AxisGeometryError> {
    let cell_start = AxisPosition::new(index, 0.0)?;
    let extent = snapshot.extent_at(index)?;
    let viewport = f64::from(viewport_extent.max(0.0));
    let target = match alignment {
        RevealAlignment::Start => cell_start,
        RevealAlignment::Center => snapshot.advance(cell_start, -(viewport - extent) / 2.0)?,
        RevealAlignment::End => snapshot.advance(cell_start, extent - viewport)?,
        RevealAlignment::Nearest => {
            let leading = snapshot.relative_offset(current, index)?;
            if leading < 0.0 {
                cell_start
            } else if leading + extent > viewport {
                snapshot.advance(cell_start, extent - viewport)?
            } else {
                current
            }
        }
    };
    VirtualGridElement::clamp_axis_position(snapshot, target, viewport_extent)
}

fn anchored_scrollbar_metrics(
    snapshot: &AxisExtentSnapshot,
    position: AxisPosition,
    bounded: bool,
    viewport_extent: f32,
) -> ScrollbarAxisMetrics {
    if !bounded || !viewport_extent.is_finite() || viewport_extent < 0.0 {
        return ScrollbarAxisMetrics::FITS;
    }
    let Ok(total) = snapshot.estimated_total() else {
        return ScrollbarAxisMetrics::FITS;
    };
    if total <= f64::from(viewport_extent) + 0.5 {
        return ScrollbarAxisMetrics::FITS;
    }
    let Ok(fraction) = snapshot.scroll_fraction(position, f64::from(viewport_extent)) else {
        return ScrollbarAxisMetrics::FITS;
    };
    ScrollbarAxisMetrics::new(true, f64::from(viewport_extent) / total, fraction)
        .unwrap_or(ScrollbarAxisMetrics::FITS)
}

impl VirtualGridElement {
    /// Advance the viewport authority for one layout transaction without
    /// reconciling or laying out realized children.
    ///
    /// Compound virtualizers call this before deriving dependent frozen bands,
    /// headers, projections, or demand. Scrollbar actions and momentum are
    /// consumed here so every dependent observes the exact position that the
    /// subsequent child layout will use in the same frame.
    pub fn advance_layout_authority(&mut self, constraints: BoxConstraints, ctx: &LayoutCtx) {
        let now = ctx.animation_time();
        self.last_frame_time = now;
        self.current_animation_policy = ctx.animation_policy();

        self.apply_pending_scrollbar_action();
        self.consume_momentum_updates(now);
        self.spring_back_if_decay_crossed_edge();

        let bounded_width = constraints.has_bounded_width();
        let bounded_height = constraints.has_bounded_height();
        self.viewport = Size::new(
            if bounded_width {
                constraints.max.width
            } else {
                estimated_total_f32(&self.cols)
            },
            if bounded_height {
                constraints.max.height
            } else {
                estimated_total_f32(&self.rows)
            },
        );
        self.last_layout_bounded_width = bounded_width;
        self.last_layout_bounded_height = bounded_height;

        if self.row_measurement_ownership == RowMeasurementOwnership::Grid {
            let published_rows = self.rows.snapshot();
            if published_rows.lineage() == self.row_snapshot.lineage()
                && published_rows.version() >= self.row_snapshot.version()
            {
                self.row_snapshot = published_rows;
            }
        }
        let published_columns = self.cols.snapshot();
        if published_columns.lineage() == self.column_snapshot.lineage()
            && published_columns.version() >= self.column_snapshot.version()
        {
            self.column_snapshot = published_columns;
        }
        let clamped = self.clamp_position_to_viewport();
        self.cancel_momentum_after_edge_clamp(clamped && !self.physics.rubber_band);
    }

    /// Preflight a complete axis-owner replacement at an explicit position.
    pub fn prepare_axis_adoption_at(
        &self,
        rows: AxisExtents,
        columns: AxisExtents,
        position: GridPosition,
        viewport: Size,
        now: Instant,
    ) -> Result<PreparedGridAxisAdoption, AxisGeometryError> {
        let row_snapshot = rows.snapshot();
        let column_snapshot = columns.snapshot();
        let prepared = self.prepare_viewport_for_axis_snapshots_at(
            row_snapshot.clone(),
            column_snapshot.clone(),
            position,
            viewport,
            now,
        )?;
        let owner_or_position_changed = !row_snapshot.same_state(&self.row_snapshot)
            || !column_snapshot.same_state(&self.column_snapshot)
            || prepared.position != self.viewport_state.position;
        let viewport_state = GridViewportState {
            position: prepared.position,
            local_displacement: if owner_or_position_changed {
                Point::ZERO
            } else {
                self.viewport_state.local_displacement
            },
        };
        Ok(PreparedGridAxisAdoption {
            owner_id: self.id,
            rows,
            columns,
            prepared,
            viewport_state,
            expected_rows: self.row_snapshot.clone(),
            expected_columns: self.column_snapshot.clone(),
            expected_viewport_state: self.viewport_state,
        })
    }

    fn validate_axis_adoption(
        &self,
        adoption: &PreparedGridAxisAdoption,
    ) -> Result<(), AxisGeometryError> {
        if self.id != adoption.owner_id
            || !self.row_snapshot.same_state(&adoption.expected_rows)
            || !self.column_snapshot.same_state(&adoption.expected_columns)
            || self.viewport_state != adoption.expected_viewport_state
        {
            return Err(AxisGeometryError::StaleSnapshot);
        }
        if !adoption.rows.snapshot().same_state(&adoption.prepared.rows)
            || !adoption
                .columns
                .snapshot()
                .same_state(&adoption.prepared.columns)
        {
            return Err(AxisGeometryError::StaleSnapshot);
        }
        Ok(())
    }

    fn commit_validated_axis_adoption(&mut self, adoption: PreparedGridAxisAdoption) {
        self.rows = adoption.rows;
        self.cols = adoption.columns;
        self.row_snapshot = adoption.prepared.rows.clone();
        self.column_snapshot = adoption.prepared.columns.clone();
        self.viewport_state = adoption.viewport_state;
        self.row_measure_scratch.clear();
        self.pending_row_measurements.clear();
        self.cells_pending_measure.clear();
        self.column_intrinsic_scratch.clear();
        self.pending_column_intrinsic_measurements.clear();
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        self.prepared_viewport = Some(adoption.prepared);
        self.sync_scrollbar_metrics();
    }

    /// Atomically adopt one or two independently preflighted retained grids.
    ///
    /// Every stale-state and owner-identity check completes before either grid
    /// is mutated. The private commit phase contains no fallible provider or
    /// geometry work, so a frozen/scrolled pair can never expose a mixed axis
    /// transaction. Child geometry is refreshed by the caller's subsequent
    /// layout against the already prepared viewport.
    pub fn adopt_prepared_axis_pair(
        &mut self,
        adoption: PreparedGridAxisAdoption,
        peer: Option<(&mut Self, PreparedGridAxisAdoption)>,
    ) -> Result<(), AxisGeometryError> {
        self.validate_axis_adoption(&adoption)?;
        if let Some((grid, peer_adoption)) = peer.as_ref() {
            grid.validate_axis_adoption(peer_adoption)?;
        }

        self.commit_validated_axis_adoption(adoption);
        if let Some((grid, peer_adoption)) = peer {
            grid.commit_validated_axis_adoption(peer_adoption);
        }
        Ok(())
    }

    /// Adopt new kinetic scrolling policy without replacing the retained grid.
    /// Disabling physics cancels any in-flight motion immediately.
    pub fn set_physics(&mut self, physics: ScrollPhysics) {
        self.physics = physics;
        self.momentum.set_physics(physics);
        self.refresh_momentum_ticker();
    }

    #[must_use]
    pub const fn physics(&self) -> ScrollPhysics {
        self.physics
    }

    /// Adopt direct scroll/reveal ownership without replacing retained cells.
    pub fn set_scroll_input_enabled(&mut self, enabled: bool) {
        if self.scroll_input_enabled == enabled {
            return;
        }
        self.scroll_input_enabled = enabled;
        if !enabled {
            self.momentum.cancel();
            self.refresh_momentum_ticker();
        }
    }

    #[must_use]
    pub const fn scroll_input_enabled(&self) -> bool {
        self.scroll_input_enabled
    }

    /// Adopt a new scrollbar policy for a directly retained grid child.
    ///
    /// Returns `true` when live scrollbar nodes were removed immediately.
    /// Additions remain layout-owned because overflow is resolved only under
    /// authoritative bounded constraints.
    pub fn set_scrollbar_visibility(
        &mut self,
        visibility: ScrollbarVisibility,
        ctx: &mut BuildContext,
    ) -> bool {
        if self.scrollbar_visibility == visibility {
            return false;
        }
        self.scrollbar_visibility = visibility;
        self.scrollbar_opacity
            .reset_to(scrollbar_rest_opacity(visibility));
        self.scrollbar_idle_handle = None;
        {
            let mut shared = self.scrollbar_shared.lock();
            shared.visibility = visibility;
            shared.idle_fade_pending = false;
            shared.idle_fade_deadline = None;
        }

        if !matches!(visibility, ScrollbarVisibility::Hidden) {
            return false;
        }

        // Remove in descending slot order so the first removal cannot shift
        // the second slot. Cell slots always precede scrollbar slots.
        let vertical = self.v_scrollbar_slot.take();
        let horizontal = self.h_scrollbar_slot.take();
        let mut to_remove: Vec<usize> = vertical.into_iter().chain(horizontal).collect();
        to_remove.sort_unstable_by(|left, right| right.cmp(left));
        if to_remove.is_empty() {
            return false;
        }
        let (storage, runtime) = self.teardown_conveyance(ctx);
        for slot in to_remove {
            let mut node = self.children.remove(slot);
            self.child_bounds.remove(slot);
            Reconciler::unmount_tree_with_cleanup(node.as_mut(), storage.as_ref(), &runtime);
        }
        // As in a layout-time removal, the removed bars never get their
        // `MouseLeft`: release their hold and park the visuals at rest, so a
        // bar a later policy mounts starts unlit and collapsed.
        {
            let mut shared = self.scrollbar_shared.lock();
            if vertical.is_some() {
                shared.release_hold(Axis::Vertical);
            }
            if horizontal.is_some() {
                shared.release_hold(Axis::Horizontal);
            }
        }
        self.rest_scrollbar_visuals();
        true
    }

    #[must_use]
    pub const fn scrollbar_visibility(&self) -> ScrollbarVisibility {
        self.scrollbar_visibility
    }

    fn maximum_position(
        snapshot: &AxisExtentSnapshot,
        viewport_extent: f32,
    ) -> Result<AxisPosition, AxisGeometryError> {
        snapshot.position_at_scroll_fraction(1.0, f64::from(viewport_extent.max(0.0)))
    }

    fn signed_distance(
        snapshot: &AxisExtentSnapshot,
        from: AxisPosition,
        to: AxisPosition,
    ) -> Result<f64, AxisGeometryError> {
        Ok(snapshot.relative_offset(from, to.leading())? + to.intra_cell())
    }

    fn clamp_axis_position(
        snapshot: &AxisExtentSnapshot,
        position: AxisPosition,
        viewport_extent: f32,
    ) -> Result<AxisPosition, AxisGeometryError> {
        let normalized = match snapshot.normalize(position) {
            Ok(position) => position,
            Err(AxisGeometryError::IndexOutOfBounds) if position.leading() >= snapshot.count() => {
                AxisPosition::new(snapshot.count(), 0.0)?
            }
            Err(error) => return Err(error),
        };
        let maximum = Self::maximum_position(snapshot, viewport_extent)?;
        if Self::signed_distance(snapshot, maximum, normalized)? > 0.0 {
            Ok(maximum)
        } else {
            Ok(normalized)
        }
    }

    fn candidate_viewport_state_for_snapshots(
        &self,
        rows: &AxisExtentSnapshot,
        columns: &AxisExtentSnapshot,
    ) -> Result<GridViewportState, AxisGeometryError> {
        let mut row_position = match rows.normalize(self.viewport_state.position.rows) {
            Ok(position) => position,
            Err(AxisGeometryError::IndexOutOfBounds)
                if self.viewport_state.position.rows.leading() >= rows.count() =>
            {
                AxisPosition::new(rows.count(), 0.0)?
            }
            Err(error) => return Err(error),
        };
        let mut column_position = match columns.normalize(self.viewport_state.position.columns) {
            Ok(position) => position,
            Err(AxisGeometryError::IndexOutOfBounds)
                if self.viewport_state.position.columns.leading() >= columns.count() =>
            {
                AxisPosition::new(columns.count(), 0.0)?
            }
            Err(error) => return Err(error),
        };

        if self.last_layout_bounded_height {
            row_position = Self::clamp_axis_position(rows, row_position, self.viewport.height)?;
        }
        if self.last_layout_bounded_width {
            column_position =
                Self::clamp_axis_position(columns, column_position, self.viewport.width)?;
        }
        let displacement_cap = if self.physics.rubber_band {
            self.physics.max_overscroll.max(0.0)
        } else {
            0.0
        };
        Ok(GridViewportState {
            position: GridPosition {
                rows: row_position,
                columns: column_position,
            },
            local_displacement: Point::new(
                self.viewport_state
                    .local_displacement
                    .x
                    .clamp(-displacement_cap, displacement_cap),
                self.viewport_state
                    .local_displacement
                    .y
                    .clamp(-displacement_cap, displacement_cap),
            ),
        })
    }

    fn clamp_position_to_viewport(&mut self) -> bool {
        let previous = self.viewport_state;
        if self.last_layout_bounded_height
            && let Ok(rows) = Self::clamp_axis_position(
                &self.row_snapshot,
                self.viewport_state.position.rows,
                self.viewport.height,
            )
        {
            self.viewport_state.position.rows = rows;
        }
        if self.last_layout_bounded_width
            && let Ok(columns) = Self::clamp_axis_position(
                &self.column_snapshot,
                self.viewport_state.position.columns,
                self.viewport.width,
            )
        {
            self.viewport_state.position.columns = columns;
        }
        let cap = if self.physics.rubber_band {
            self.physics.max_overscroll.max(0.0)
        } else {
            0.0
        };
        self.viewport_state.local_displacement.x =
            self.viewport_state.local_displacement.x.clamp(-cap, cap);
        self.viewport_state.local_displacement.y =
            self.viewport_state.local_displacement.y.clamp(-cap, cap);
        self.viewport_state != previous
    }

    /// A friction controller has no useful work left once its proposed offset
    /// crosses a bounded content edge. Cancel it immediately and pause the
    /// momentum registration instead of producing no-op frames until natural
    /// simulation settlement.
    fn cancel_momentum_after_edge_clamp(&mut self, clamped: bool) {
        if clamped && self.momentum.is_active() {
            self.momentum.cancel();
            self.refresh_momentum_ticker();
        }
    }

    fn commit_direct_position(&mut self, target: GridPosition, now: Instant) -> Option<Point> {
        let previous = self.viewport_state;
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        self.viewport_state.position = target;
        self.viewport_state.local_displacement = Point::ZERO;
        self.clamp_position_to_viewport();
        let current = self.viewport_state;
        if current == previous {
            return None;
        }
        self.last_frame_time = now;
        self.refresh_cell_bounds();
        self.note_scroll_change();
        let x = Self::signed_distance(
            &self.column_snapshot,
            previous.position.columns,
            current.position.columns,
        )
        .ok()
        .and_then(checked_local_f32)
        .unwrap_or(0.0);
        let y = Self::signed_distance(
            &self.row_snapshot,
            previous.position.rows,
            current.position.rows,
        )
        .ok()
        .and_then(checked_local_f32)
        .unwrap_or(0.0);
        Some(Point::new(
            -x + previous.local_displacement.x - current.local_displacement.x,
            -y + previous.local_displacement.y - current.local_displacement.y,
        ))
    }

    #[inline]
    #[must_use]
    pub const fn position(&self) -> GridPosition {
        self.viewport_state.position
    }

    #[inline]
    #[must_use]
    pub const fn viewport_state(&self) -> GridViewportState {
        self.viewport_state
    }

    /// Exposes the exact retained row-metric state to framework diagnostics.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn row_metrics_snapshot(&self) -> AxisExtentSnapshot {
        self.row_snapshot.clone()
    }

    fn layout_position(&self) -> GridPosition {
        GridPosition {
            rows: if self.last_layout_bounded_height {
                self.viewport_state.position.rows
            } else {
                AxisPosition::START
            },
            columns: if self.last_layout_bounded_width {
                self.viewport_state.position.columns
            } else {
                AxisPosition::START
            },
        }
    }

    pub fn set_position(&mut self, position: GridPosition) -> Result<(), AxisGeometryError> {
        let rows = self.row_snapshot.normalize(position.rows)?;
        let columns = self.column_snapshot.normalize(position.columns)?;
        self.viewport_state = GridViewportState {
            position: GridPosition { rows, columns },
            local_displacement: Point::ZERO,
        };
        self.clamp_position_to_viewport();
        self.prepared_viewport = None;
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        self.refresh_cell_bounds();
        self.sync_scrollbar_metrics();
        Ok(())
    }

    /// One-way mirror adoption for compound widgets. This never starts local
    /// physics or scrollbar activity.
    pub fn set_synchronized_viewport_state(
        &mut self,
        state: GridViewportState,
    ) -> Result<(), AxisGeometryError> {
        let rows = self.row_snapshot.normalize(state.position.rows)?;
        let columns = self.column_snapshot.normalize(state.position.columns)?;
        self.viewport_state = GridViewportState {
            position: GridPosition { rows, columns },
            local_displacement: state.local_displacement,
        };
        self.clamp_position_to_viewport();
        self.prepared_viewport = None;
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        self.refresh_cell_bounds();
        self.sync_scrollbar_metrics();
        Ok(())
    }

    pub fn set_axis_snapshots(
        &mut self,
        rows: AxisExtentSnapshot,
        columns: AxisExtentSnapshot,
    ) -> Result<(), AxisGeometryError> {
        let viewport_state = self.candidate_viewport_state_for_snapshots(&rows, &columns)?;

        // Adopt the immutable geometry pair only after both axes have passed
        // every bounded-viewport query. Provider failure is transactional: it
        // must not expose a mixed snapshot pair or partially clamped position.
        self.row_snapshot = rows;
        self.column_snapshot = columns;
        self.viewport_state = viewport_state;
        self.prepared_viewport = None;
        self.refresh_cell_bounds();
        Ok(())
    }

    /// Create an unmounted retained-grid replacement with a fresh local
    /// content-revision lineage.
    ///
    /// This is the checked escape hatch for an owning compound virtualizer
    /// whose private monotonic revision counter is exhausted. The replacement
    /// keeps only immutable configuration, state-construction plumbing, the
    /// exact validated axis snapshots, and the clamped anchored position.
    /// Realized children, pins, measurements, prepared bundles, motion,
    /// scrollbar sessions, and lifecycle ownership intentionally start fresh.
    /// The caller must deep-unmount the old element and deep-mount this one.
    pub fn fresh_content_lineage_replacement(&self) -> Result<Self, AxisGeometryError> {
        let candidate =
            self.candidate_viewport_state_for_snapshots(&self.row_snapshot, &self.column_snapshot)?;
        // Validate the complete current bounded window before constructing a
        // replacement. This catches provider failures beyond anchor clamping
        // and guarantees the caller never swaps out the last usable child.
        let prepared = Self::prepare_viewport_with(
            &self.row_snapshot,
            &self.column_snapshot,
            self.cache_margin,
            candidate.position,
            self.viewport,
        )?;
        self.realization_budget
            .authorize(prepared.window.overscan, 0)?;

        let id = ElementId::new();
        let scrollbar_style = self.scrollbar_style.clone();
        let rest_opacity = scrollbar_rest_opacity(self.scrollbar_visibility);
        Ok(Self {
            id,
            rows: self.rows.clone(),
            cols: self.cols.clone(),
            row_snapshot: self.row_snapshot.clone(),
            column_snapshot: self.column_snapshot.clone(),
            builder: Arc::clone(&self.builder),
            cache_margin: self.cache_margin,
            realization_budget: self.realization_budget,
            content_update: GridContentUpdate::new(0, GridChangeSet::none()),
            pending_content_update: None,
            physics: self.physics,
            scroll_input_enabled: self.scroll_input_enabled,
            children: Vec::new(),
            child_bounds: Vec::new(),
            cell_to_slot: FxHashMap::default(),
            slot_to_cell: Vec::new(),
            row_bounds_cache: AxisBoundsCache::default(),
            column_bounds_cache: AxisBoundsCache::default(),
            identity_to_slot: FxHashMap::default(),
            slot_to_identity: Vec::new(),
            realized_window: None,
            recycle_scratch: Vec::new(),
            row_measure_scratch: FxHashMap::default(),
            cells_pending_measure: FxHashSet::default(),
            pending_row_measurements: Vec::new(),
            row_measurement_ownership: self.row_measurement_ownership,
            slot_measures_column_intrinsic: Vec::new(),
            column_intrinsic_cell_count: 0,
            column_intrinsic_scratch: FxHashMap::default(),
            pending_column_intrinsic_measurements: Vec::new(),
            viewport_state: GridViewportState {
                position: candidate.position,
                local_displacement: Point::ZERO,
            },
            prepared_viewport: None,
            realization_blocked: None,
            realization_suspended: false,
            pinned_identities: FxHashSet::default(),
            viewport: self.viewport,
            last_layout_bounded_width: self.last_layout_bounded_width,
            last_layout_bounded_height: self.last_layout_bounded_height,
            precise_delta_bank: crate::input::PreciseDeltaBank::default(),
            momentum: MomentumState::new(self.physics),
            momentum_ticker: None,
            v_scrollbar_id: ElementId::new(),
            h_scrollbar_id: ElementId::new(),
            v_scrollbar_slot: None,
            h_scrollbar_slot: None,
            scrollbar_visibility: self.scrollbar_visibility,
            scrollbar_shared: Arc::new(Mutex::new(ScrollbarShared {
                layout_owner_id: Some(id),
                visibility: self.scrollbar_visibility,
                opacity: rest_opacity,
                style: scrollbar_style.clone(),
                ..ScrollbarShared::default()
            })),
            scrollbar_drag: None,
            scrollbar_opacity: AnimatedField::new(rest_opacity),
            scrollbar_strip_thickness: AnimatedField::new(scrollbar_style.thickness),
            scrollbar_track_alpha: AnimatedField::new(0.0),
            scrollbar_idle_handle: None,
            scrollbar_style,
            current_animation_policy: self.current_animation_policy,
            last_frame_time: self.last_frame_time,
            mount_ctx: None,
            state_storage: self.state_storage.clone(),
            dirty_registry: self.dirty_registry.clone(),
            redraw_signal: self.redraw_signal.clone(),
            diagnostics: GridDiagnostics::default(),
        })
    }

    /// Replace the row-axis owner and adopt its current immutable snapshot.
    ///
    /// Compound virtualizers use this when a source dimension or measurement
    /// policy creates a deliberate new lineage. Retained cell identity is
    /// preserved; callers pair the replacement with an appropriate bounded
    /// content reset when coordinates may have been reinterpreted.
    pub fn set_row_extents(&mut self, rows: AxisExtents) -> Result<(), AxisGeometryError> {
        let row_snapshot = rows.snapshot();
        let normalized = match row_snapshot.normalize(self.viewport_state.position.rows) {
            Ok(position) => position,
            Err(AxisGeometryError::IndexOutOfBounds)
                if self.viewport_state.position.rows.leading() >= row_snapshot.count() =>
            {
                AxisPosition::new(row_snapshot.count(), 0.0)?
            }
            Err(error) => return Err(error),
        };
        let corrected = if self.last_layout_bounded_height {
            Self::clamp_axis_position(&row_snapshot, normalized, self.viewport.height)?
        } else {
            normalized
        };

        // Commit only after every candidate validation succeeds. A failed
        // replacement must leave the old owner/snapshot pair intact.
        self.rows = rows;
        self.row_snapshot = row_snapshot;
        self.viewport_state.position.rows = corrected;
        self.row_measure_scratch.clear();
        self.pending_row_measurements.clear();
        self.cells_pending_measure.clear();
        self.prepared_viewport = None;
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        self.refresh_cell_bounds();
        self.sync_scrollbar_metrics();
        Ok(())
    }

    /// Replace the column-axis owner and adopt its current immutable snapshot.
    ///
    /// Compound two-dimensional virtualizers use this when a semantic column
    /// segment moves to a deliberate new metric lineage. The replacement is
    /// transactional: invalid candidate geometry leaves the previous owner,
    /// snapshot, and anchored position untouched.
    pub fn set_column_extents(&mut self, columns: AxisExtents) -> Result<(), AxisGeometryError> {
        let column_snapshot = columns.snapshot();
        let normalized = match column_snapshot.normalize(self.viewport_state.position.columns) {
            Ok(position) => position,
            Err(AxisGeometryError::IndexOutOfBounds)
                if self.viewport_state.position.columns.leading() >= column_snapshot.count() =>
            {
                AxisPosition::new(column_snapshot.count(), 0.0)?
            }
            Err(error) => return Err(error),
        };
        let corrected = if self.last_layout_bounded_width {
            Self::clamp_axis_position(&column_snapshot, normalized, self.viewport.width)?
        } else {
            normalized
        };

        self.cols = columns;
        self.column_snapshot = column_snapshot;
        self.viewport_state.position.columns = corrected;
        self.column_intrinsic_scratch.clear();
        self.pending_column_intrinsic_measurements.clear();
        self.prepared_viewport = None;
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        self.refresh_cell_bounds();
        self.sync_scrollbar_metrics();
        Ok(())
    }

    pub fn set_cell_builder(&mut self, builder: CellBuilder) {
        self.builder = builder;
    }

    pub fn apply_content_update(
        &mut self,
        update: GridContentUpdate,
    ) -> Result<(), AxisGeometryError> {
        self.accumulate_content_update(update);
        Ok(())
    }

    fn accumulate_content_update(&mut self, update: GridContentUpdate) {
        if update.revision <= self.content_update.revision {
            return;
        }
        let changes = if let Some(mut pending) = self.pending_content_update.take() {
            if update.revision != pending.revision.saturating_add(1) {
                GridChangeSet::reset()
            } else {
                pending.changes.coalesce(&update.changes, 16);
                pending.changes
            }
        } else if update.revision != self.content_update.revision.saturating_add(1) {
            GridChangeSet::reset()
        } else {
            update.changes.clone()
        };
        let accumulated = GridContentUpdate::new(update.revision, changes);
        self.content_update = accumulated.clone();
        self.pending_content_update = Some(accumulated);
    }

    pub fn prepare_viewport(
        &self,
        viewport: Size,
        _now: Instant,
    ) -> Result<PreparedGridViewport, AxisGeometryError> {
        self.prepare_viewport_at(self.viewport_state.position, viewport)
    }

    /// Prepare an exact viewport against a candidate immutable snapshot pair
    /// without mutating this retained grid.
    ///
    /// Compound virtualizers use this to validate source geometry and its
    /// complete bounded window before adopting either axis. The returned
    /// bundle can be committed with [`Self::set_axis_snapshots`] followed by
    /// [`Self::set_prepared_viewport`]; both methods revalidate the exact
    /// snapshot state and position, so a failed transaction leaves the prior
    /// geometry visible.
    pub fn prepare_viewport_for_axis_snapshots(
        &self,
        rows: AxisExtentSnapshot,
        columns: AxisExtentSnapshot,
        viewport: Size,
        _now: Instant,
    ) -> Result<PreparedGridViewport, AxisGeometryError> {
        let state = self.candidate_viewport_state_for_snapshots(&rows, &columns)?;
        let prepared = Self::prepare_viewport_with(
            &rows,
            &columns,
            self.cache_margin,
            state.position,
            viewport,
        )?;
        self.validate_prepared_budget(&prepared)?;
        Ok(prepared)
    }

    /// Prepare an exact candidate snapshot pair at an explicit logical
    /// position without mutating the retained grid.
    ///
    /// Compound virtualizers use this to validate every peer segment before
    /// adopting any new axis owner. The position is normalized and clamped
    /// against the candidate pair and supplied viewport, so the returned
    /// bundle can be committed only after all peers validate successfully.
    pub fn prepare_viewport_for_axis_snapshots_at(
        &self,
        rows: AxisExtentSnapshot,
        columns: AxisExtentSnapshot,
        position: GridPosition,
        viewport: Size,
        _now: Instant,
    ) -> Result<PreparedGridViewport, AxisGeometryError> {
        if !viewport.width.is_finite() || !viewport.height.is_finite() {
            return Err(AxisGeometryError::NonFiniteExtent);
        }
        if viewport.width < 0.0 || viewport.height < 0.0 {
            return Err(AxisGeometryError::NegativeExtent);
        }
        let position = GridPosition {
            rows: Self::clamp_axis_position(
                &rows,
                rows.normalize(position.rows)?,
                viewport.height,
            )?,
            columns: Self::clamp_axis_position(
                &columns,
                columns.normalize(position.columns)?,
                viewport.width,
            )?,
        };
        let prepared =
            Self::prepare_viewport_with(&rows, &columns, self.cache_margin, position, viewport)?;
        self.validate_prepared_budget(&prepared)?;
        Ok(prepared)
    }

    fn prepare_viewport_at(
        &self,
        position: GridPosition,
        viewport: Size,
    ) -> Result<PreparedGridViewport, AxisGeometryError> {
        let prepared = Self::prepare_viewport_with(
            &self.row_snapshot,
            &self.column_snapshot,
            self.cache_margin,
            position,
            viewport,
        )?;
        self.validate_prepared_budget(&prepared)?;
        Ok(prepared)
    }

    fn prepare_viewport_with(
        rows: &AxisExtentSnapshot,
        columns: &AxisExtentSnapshot,
        cache_margin: f32,
        position: GridPosition,
        viewport: Size,
    ) -> Result<PreparedGridViewport, AxisGeometryError> {
        if !viewport.width.is_finite() || !viewport.height.is_finite() {
            return Err(AxisGeometryError::NonFiniteExtent);
        }
        if viewport.width < 0.0 || viewport.height < 0.0 {
            return Err(AxisGeometryError::NegativeExtent);
        }
        let row_request = AxisWindowRequest {
            position: position.rows,
            viewport_extent: f64::from(viewport.height),
            overscan_before: f64::from(cache_margin),
            overscan_after: f64::from(cache_margin),
            predicted_before: 0.0,
            predicted_after: 0.0,
        };
        let column_request = AxisWindowRequest {
            position: position.columns,
            viewport_extent: f64::from(viewport.width),
            overscan_before: f64::from(cache_margin),
            overscan_after: f64::from(cache_margin),
            predicted_before: 0.0,
            predicted_after: 0.0,
        };
        let window = calculate_grid_window(rows, columns, row_request, column_request)?;
        Ok(PreparedGridViewport {
            rows: rows.clone(),
            columns: columns.clone(),
            position,
            viewport,
            window,
            row_request,
            column_request,
        })
    }

    fn validate_prepared_budget(
        &self,
        prepared: &PreparedGridViewport,
    ) -> Result<(), AxisGeometryError> {
        self.realization_budget
            .authorize(prepared.window.overscan, self.pinned_identities.len())
    }

    /// Replace the exact per-frame realization authorization.
    pub fn set_realization_budget(&mut self, budget: super::RealizationBudget) {
        self.realization_budget = budget;
        self.prepared_viewport = None;
    }

    #[must_use]
    pub const fn realization_budget(&self) -> super::RealizationBudget {
        self.realization_budget
    }

    #[must_use]
    pub fn pinned_count(&self) -> usize {
        self.pinned_identities.len()
    }

    pub fn clear_pins(&mut self) {
        self.pinned_identities.clear();
    }

    pub fn set_prepared_viewport(
        &mut self,
        prepared: PreparedGridViewport,
    ) -> Result<(), AxisGeometryError> {
        self.validate_prepared_budget(&prepared)?;
        if prepared.rows.lineage() != self.row_snapshot.lineage()
            || prepared.columns.lineage() != self.column_snapshot.lineage()
        {
            return Err(AxisGeometryError::LineageMismatch);
        }
        if prepared.rows.version() != self.row_snapshot.version()
            || prepared.columns.version() != self.column_snapshot.version()
            || !prepared.rows.same_state(&self.row_snapshot)
            || !prepared.columns.same_state(&self.column_snapshot)
        {
            return Err(AxisGeometryError::StaleSnapshot);
        }
        if prepared.position != self.viewport_state.position
            || prepared.row_request.position != prepared.position.rows
            || prepared.column_request.position != prepared.position.columns
            || prepared.row_request.viewport_extent != f64::from(prepared.viewport.height)
            || prepared.column_request.viewport_extent != f64::from(prepared.viewport.width)
        {
            return Err(AxisGeometryError::InvalidRange);
        }
        if self.prepared_viewport.as_ref().is_some_and(|current| {
            current.rows.same_state(&prepared.rows)
                && current.columns.same_state(&prepared.columns)
                && current.position == prepared.position
                && current.viewport == prepared.viewport
                && current.window == prepared.window
                && current.row_request == prepared.row_request
                && current.column_request == prepared.column_request
        }) {
            return Ok(());
        }
        let exact = calculate_grid_window(
            &prepared.rows,
            &prepared.columns,
            prepared.row_request,
            prepared.column_request,
        )?;
        if exact != prepared.window
            || !cell_range_contains(prepared.window.overscan, prepared.window.visible)
            || !cell_range_contains(prepared.window.predicted, prepared.window.overscan)
        {
            return Err(AxisGeometryError::InvalidRange);
        }
        self.prepared_viewport = Some(prepared);
        Ok(())
    }

    pub fn reveal_cell(
        &mut self,
        cell: CellVicinity,
        alignment: RevealAlignment,
    ) -> Result<GridPosition, AxisGeometryError> {
        let rows = reveal_axis(
            &self.row_snapshot,
            self.viewport_state.position.rows,
            cell.row,
            self.viewport.height,
            alignment,
        )?;
        let columns = reveal_axis(
            &self.column_snapshot,
            self.viewport_state.position.columns,
            cell.col,
            self.viewport.width,
            alignment,
        )?;
        let position = GridPosition { rows, columns };
        self.set_position(position)?;
        Ok(position)
    }

    pub fn pin_cell(&mut self, cell: CellVicinity) -> Result<GridCellIdentity, AxisGeometryError> {
        self.pin_cell_with_identity_refresh(cell, false)
    }

    /// Pin a coordinate while explicitly refreshing its builder-owned stable
    /// identity. Compound virtualizers use this when their source revision is
    /// newer than the grid content update they are about to publish: the
    /// currently realized placeholder may still carry the previous identity.
    pub fn refresh_cell_pin_identity(
        &mut self,
        cell: CellVicinity,
    ) -> Result<GridCellIdentity, AxisGeometryError> {
        self.pin_cell_with_identity_refresh(cell, true)
    }

    fn pin_cell_with_identity_refresh(
        &mut self,
        cell: CellVicinity,
        force_identity_refresh: bool,
    ) -> Result<GridCellIdentity, AxisGeometryError> {
        if cell.row >= self.row_snapshot.count() || cell.col >= self.column_snapshot.count() {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        let retained_identity = self
            .cell_to_slot
            .get(&cell)
            .and_then(|slot| self.slot_to_identity.get(*slot))
            .cloned();
        let retained_is_pinned = retained_identity
            .as_ref()
            .is_some_and(|identity| self.pinned_identities.contains(identity));
        let prepared = self.prepare_viewport_at(self.viewport_state.position, self.viewport)?;
        // A retained pin at this coordinate is replaced, never accumulated,
        // when the current builder publishes a different identity (for
        // example a loading placeholder becoming a stable ready cell). This
        // upper bound preserves fail-before-builder budget behavior while
        // allowing an identity replacement at the exact pin limit.
        let prospective_pins = if retained_is_pinned {
            self.pinned_identities.len()
        } else {
            self.pinned_identities.len().checked_add(1).ok_or(
                AxisGeometryError::RealizationBudgetExceeded {
                    required: u128::MAX,
                    limit: self.realization_budget.max_frame_items(),
                },
            )?
        };
        self.realization_budget
            .authorize(prepared.window.overscan, prospective_pins)?;
        let retained_requires_refresh = self
            .pending_content_update
            .as_ref()
            .is_some_and(|update| update.changes.intersects(cell.row, cell.col))
            || force_identity_refresh;
        if let Some(identity) = retained_identity.as_ref()
            && !retained_requires_refresh
        {
            self.pinned_identities.insert(identity.clone());
            return Ok(identity.clone());
        }
        let identity = (self.builder)(cell)
            .map(|built| built.identity)
            .ok_or(AxisGeometryError::IndexOutOfBounds)?;
        if retained_is_pinned
            && retained_identity
                .as_ref()
                .is_some_and(|retained| retained != &identity)
            && let Some(retained) = retained_identity.as_ref()
        {
            self.pinned_identities.remove(retained);
        }
        self.pinned_identities.insert(identity.clone());
        Ok(identity)
    }

    pub fn unpin_identity(&mut self, identity: &GridCellIdentity) {
        self.pinned_identities.remove(identity);
    }

    /// Set the explicit owner of row measurement publication.
    pub fn set_row_measurement_ownership(&mut self, ownership: RowMeasurementOwnership) {
        self.row_measurement_ownership = ownership;
    }

    /// Drain the sorted row maxima produced by the latest layout. In parent
    /// ownership mode these remain unpublished until the compound parent folds
    /// all peer grids and calls [`Self::accept_parent_row_snapshot`].
    pub fn take_row_measurements(&mut self) -> Vec<AxisMeasurement> {
        std::mem::take(&mut self.pending_row_measurements)
    }

    /// Adopt the exact row snapshot already published by the compound parent.
    /// Column position and local displacement remain untouched. Child geometry
    /// is refreshed by the required restretch layout, keeping this adoption
    /// free of provider queries and avoiding publication of stale bounds.
    pub fn accept_parent_row_snapshot(
        &mut self,
        rows: AxisExtentSnapshot,
        corrected_position: AxisPosition,
    ) -> Result<(), AxisGeometryError> {
        if rows.lineage() != self.row_snapshot.lineage() {
            return Err(AxisGeometryError::LineageMismatch);
        }
        if rows.count() != self.row_snapshot.count() {
            return Err(AxisGeometryError::CountMismatch);
        }
        let published = self.rows.snapshot();
        if !rows.same_state(&published) || rows.version() < self.row_snapshot.version() {
            return Err(AxisGeometryError::StaleSnapshot);
        }
        let corrected_position = rows.normalize(corrected_position)?;
        self.row_snapshot = rows;
        self.viewport_state.position.rows = corrected_position;
        self.row_measure_scratch.clear();
        self.pending_row_measurements.clear();
        self.cells_pending_measure.clear();
        self.prepared_viewport = None;
        self.sync_scrollbar_metrics();
        Ok(())
    }

    /// Drain sorted, max-folded natural width reports for opted-in columns.
    pub fn take_column_intrinsic_measurements(&mut self) -> Vec<AxisMeasurement> {
        std::mem::take(&mut self.pending_column_intrinsic_measurements)
    }

    /// Number of currently realized cells. Bounded by the visible window plus
    /// cache margin — never the full grid.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[inline]
    #[must_use]
    pub fn realized_count(&self) -> usize {
        self.slot_to_cell.len()
    }

    /// Retained cell-slot capacity after warm-up. This excludes scrollbar
    /// nodes and is bounded by the largest projected viewport seen so far.
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[inline]
    #[must_use]
    pub fn retained_cell_capacity(&self) -> usize {
        self.slot_to_cell.capacity()
    }

    /// Visit the current realized cell geometry without allocating a snapshot.
    /// Coordinates and bounds are viewport-local and the walk is bounded by
    /// retained cells, never logical dimensions.
    pub fn visit_realized_cells(&self, mut visitor: impl FnMut(CellVicinity, Rect)) {
        for (slot, &cell) in self.slot_to_cell.iter().enumerate() {
            if let Some(&bounds) = self.child_bounds.get(slot) {
                visitor(cell, bounds);
            }
        }
    }

    /// Resolve the retained element identity for one currently realized or
    /// pinned coordinate without allocating or invoking the cell builder.
    ///
    /// This is the accessibility active-descendant seam: semantic projection
    /// may refer to a keyed cell while the generic grid remains unaware of
    /// table roles. The lookup is bounded O(1) and never realizes content.
    #[must_use]
    pub fn realized_cell_element_id(&self, cell: CellVicinity) -> Option<ElementId> {
        let slot = *self.cell_to_slot.get(&cell)?;
        self.children.get(slot).map(|child| child.element_id())
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub fn diagnostics_snapshot(&self) -> super::GridDiagnosticsSnapshot {
        self.diagnostics.snapshot()
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub fn realized_cells_snapshot(&self) -> Vec<RealizedGridCellSnapshot> {
        let mut cells: Vec<_> = self
            .slot_to_cell
            .iter()
            .zip(self.slot_to_identity.iter())
            .enumerate()
            .filter_map(|(slot, (&cell, identity))| {
                Some(RealizedGridCellSnapshot {
                    row: cell.row,
                    col: cell.col,
                    element_id: self.children.get(slot)?.element_id(),
                    identity_label: identity.debug_label().to_owned(),
                })
            })
            .collect();
        cells.sort_by_key(|cell| (cell.row, cell.col));
        cells
    }

    /// Build a [`BuildContext`] for layout-time cell construction, promoting to
    /// `with_state_support` when the parent supplied the plumbing (interactive
    /// cells require it).
    ///
    /// A mounted grid hands its cells the scheduler it was mounted with, so a
    /// cell change reconciled here animates as it would in a host rebuild.
    fn layout_build_context<'a>(
        &self,
        env: &'a crate::environment::Environment,
    ) -> BuildContext<'a> {
        let mut ctx = match (
            self.state_storage.as_ref(),
            self.dirty_registry.as_ref(),
            self.redraw_signal.as_ref(),
        ) {
            (Some(storage), Some(registry), Some(signal)) => BuildContext::with_state_support(
                env,
                registry.clone(),
                storage.clone(),
                signal.clone(),
            ),
            _ => BuildContext::new(env),
        };
        ctx.consume_reconcile_outcomes_in_layout();
        if let Some(mount_ctx) = self.mount_ctx.as_ref() {
            ctx.set_scheduler(Arc::clone(mount_ctx.scheduler()));
        }
        ctx
    }

    /// Realize cells newly in range, unmount cells that left range, and record
    /// each realized cell's viewport-local bounds.
    ///
    /// This only builds / unmounts and positions cells; the estimate→measure
    /// loop lives in [`Self::layout_cells`] because only the layout path can
    /// read a child's measured height back.
    fn update_visible_range(&mut self, ctx: &mut BuildContext) -> bool {
        if self.pending_content_update.is_some() {
            return self.reconcile_content_update(ctx).any_change();
        }
        let Some(window) = self.checked_visible_window() else {
            return false;
        };
        self.reconcile_visible_window(window, ctx)
    }

    fn collect_desired_content_cells(
        &mut self,
        update: &GridContentUpdate,
        window: &GridWindow,
    ) -> Vec<DesiredGridContentCell> {
        let builder = Arc::clone(&self.builder);
        let mut desired = Vec::new();
        let mut first_by_identity = FxHashMap::<GridCellIdentity, CellVicinity>::default();
        let mut duplicate_ordinal = 0_u32;
        let rows = window.overscan.rows;
        let columns = window.overscan.columns;
        let mut row = rows.start();
        while row < rows.end_exclusive() {
            let mut column = columns.start();
            while column < columns.end_exclusive() {
                let cell = CellVicinity::new(row, column);
                let rebuilt = update.changes.intersects(row, column);
                let existing_slot = self.cell_to_slot.get(&cell).copied();
                let was_reconciled = self.realized_window.is_some_and(|previous| {
                    previous.overscan.rows.contains(row)
                        && previous.overscan.columns.contains(column)
                });
                let candidate = if rebuilt || (!was_reconciled && existing_slot.is_none()) {
                    builder(cell).map(|built| {
                        let intrinsic = built.measures_column_intrinsic();
                        (built.identity, Some(built.view), intrinsic)
                    })
                } else if let Some(slot) = existing_slot {
                    self.slot_to_identity
                        .get(slot)
                        .cloned()
                        .map(|identity| (identity, None, self.slot_measures_column_intrinsic[slot]))
                } else {
                    None
                };
                if let Some(candidate) = candidate {
                    self.push_desired_content_cell(
                        &mut desired,
                        &mut first_by_identity,
                        &mut duplicate_ordinal,
                        update.revision,
                        cell,
                        candidate,
                    );
                }
                column = match column.checked_add(1) {
                    Ok(next) => next,
                    Err(_) => break,
                };
            }
            row = match row.checked_add(1) {
                Ok(next) => next,
                Err(_) => break,
            };
        }

        // Pinned realized nodes may live outside the overscan window. Content
        // damage still has to reconcile those bounded retained nodes; keeping
        // their identities alive without rebuilding their views would leave
        // stale callbacks, accessibility, or presentation policy attached.
        // Iterate retained slots only—never logical coordinates.
        for slot in 0..self.slot_to_cell.len() {
            let cell = self.slot_to_cell[slot];
            if rows.contains(cell.row) && columns.contains(cell.col) {
                continue;
            }
            let retained_identity = self.slot_to_identity[slot].clone();
            if !self.pinned_identities.contains(&retained_identity)
                || !update.changes.intersects(cell.row, cell.col)
            {
                continue;
            }
            if let Some(candidate) = builder(cell).and_then(|built| {
                if built.identity != retained_identity {
                    return None;
                }
                let intrinsic = built.measures_column_intrinsic();
                Some((built.identity, Some(built.view), intrinsic))
            }) {
                self.push_desired_content_cell(
                    &mut desired,
                    &mut first_by_identity,
                    &mut duplicate_ordinal,
                    update.revision,
                    cell,
                    candidate,
                );
            }
        }
        desired
    }

    fn push_desired_content_cell(
        &mut self,
        desired: &mut Vec<DesiredGridContentCell>,
        first_by_identity: &mut FxHashMap<GridCellIdentity, CellVicinity>,
        duplicate_ordinal: &mut u32,
        revision: u64,
        cell: CellVicinity,
        candidate: DesiredGridContentCandidate,
    ) {
        let (mut identity, view, measure_intrinsic) = candidate;
        if let Some(first) = first_by_identity.get(&identity).copied() {
            self.diagnostics
                .note_duplicate(GridIdentityError::Duplicate {
                    identity: identity.clone(),
                    first,
                    duplicate: cell,
                    revision,
                });
            identity =
                GridCellIdentity::duplicate_fallback(&identity, revision, cell, *duplicate_ordinal);
            *duplicate_ordinal = duplicate_ordinal.saturating_add(1);
        } else {
            first_by_identity.insert(identity.clone(), cell);
        }
        desired.push((cell, identity, view, measure_intrinsic));
    }

    fn reconcile_content_update(&mut self, ctx: &mut BuildContext) -> RebuildOutcome {
        let Some(update) = self.pending_content_update.clone() else {
            return RebuildOutcome::NoChange;
        };
        let Some(window) = self.checked_visible_window() else {
            return RebuildOutcome::ContentChanged;
        };

        let desired = self.collect_desired_content_cells(&update, &window);

        let mut retired = std::mem::take(&mut self.recycle_scratch);
        retired.clear();
        let mut desired_identities = FxHashSet::default();
        let mut merged = RebuildOutcome::NoChange;
        let mut structure_changed = false;

        for (cell, identity, view, measure_intrinsic) in desired {
            desired_identities.insert(identity.clone());
            if let Some(slot) = self.identity_to_slot.get(&identity).copied() {
                self.slot_to_cell[slot] = cell;
                self.set_slot_column_intrinsic(slot, measure_intrinsic);
                if let Some(view) = view {
                    self.diagnostics.note_reconciled(1);
                    if self.rows.accepts_measurements() {
                        self.cells_pending_measure.insert(cell);
                    }
                    if view.key_hash() == self.children[slot].key_hash() {
                        Reconciler::mark_tree_dirty(self.children[slot].as_mut());
                        let (outcome, type_matched) = Reconciler::reconcile_any_with_outcome(
                            view.as_ref(),
                            self.children[slot].as_mut(),
                            ctx,
                        );
                        if type_matched {
                            merged = merged.merge(outcome);
                            continue;
                        }
                    }
                    let mut fresh = view.build_any(ctx);
                    Reconciler::settle_built_tree(fresh.as_mut());
                    if let Some(mount_ctx) = self.mount_ctx.as_mut() {
                        Reconciler::mount_tree(fresh.as_mut(), mount_ctx);
                    }
                    retired.push(std::mem::replace(&mut self.children[slot], fresh));
                    self.diagnostics.note_mounts(1);
                    self.diagnostics.note_unmounts(1);
                    structure_changed = true;
                }
                continue;
            }
            let Some(view) = view else {
                continue;
            };
            let mut node = view.build_any(ctx);
            Reconciler::settle_built_tree(node.as_mut());
            if let Some(mount_ctx) = self.mount_ctx.as_mut() {
                Reconciler::mount_tree(node.as_mut(), mount_ctx);
            }
            let slot = self.slot_to_cell.len();
            self.children.insert(slot, node);
            self.child_bounds.insert(slot, Rect::ZERO);
            self.slot_to_cell.push(cell);
            self.slot_to_identity.push(identity.clone());
            self.slot_measures_column_intrinsic.push(measure_intrinsic);
            self.column_intrinsic_cell_count += usize::from(measure_intrinsic);
            self.identity_to_slot.insert(identity, slot);
            self.shift_scrollbar_slots(1);
            self.diagnostics.note_mounts(1);
            if self.rows.accepts_measurements() {
                self.cells_pending_measure.insert(cell);
            }
            structure_changed = true;
        }

        for slot in (0..self.slot_to_cell.len()).rev() {
            let identity = &self.slot_to_identity[slot];
            if desired_identities.contains(identity) || self.pinned_identities.contains(identity) {
                continue;
            }
            self.remove_cell_slot_into(slot, &mut retired);
            self.diagnostics.note_unmounts(1);
            structure_changed = true;
        }
        self.rebuild_slot_maps();

        if !retired.is_empty() {
            let (storage, runtime) = self.teardown_conveyance(ctx);
            Reconciler::unmount_trees_with_cleanup(
                retired.iter_mut().map(|node| node.as_mut()),
                storage.as_ref(),
                &runtime,
            );
            retired.clear();
        }
        self.recycle_scratch = retired;
        self.realized_window = Some(window);
        self.pending_content_update = None;
        self.diagnostics
            .note_content_update(update.changes.is_reset());
        self.diagnostics.set_realized_cells(self.slot_to_cell.len());
        self.refresh_cell_bounds();
        if structure_changed {
            RebuildOutcome::StructureChanged
        } else {
            RebuildOutcome::ContentChanged.merge(merged)
        }
    }

    /// Remove one cell-region slot without disturbing appended scrollbar
    /// nodes, handing the retired node to a batched lifecycle cleanup.
    fn remove_cell_slot_into(&mut self, slot: usize, retired: &mut Vec<ElementNode>) {
        let cell = self.slot_to_cell[slot];
        let identity = self.slot_to_identity[slot].clone();
        self.cell_to_slot.remove(&cell);
        self.identity_to_slot.remove(&identity);
        self.cells_pending_measure.remove(&cell);
        let last_cell = self.slot_to_cell.len() - 1;
        self.column_intrinsic_cell_count -= usize::from(self.slot_measures_column_intrinsic[slot]);
        if slot != last_cell {
            self.children.swap(slot, last_cell);
            self.child_bounds.swap(slot, last_cell);
            let moved_cell = self.slot_to_cell[last_cell];
            let moved_identity = self.slot_to_identity[last_cell].clone();
            self.cell_to_slot.insert(moved_cell, slot);
            self.identity_to_slot.insert(moved_identity.clone(), slot);
            self.slot_to_cell[slot] = moved_cell;
            self.slot_to_identity[slot] = moved_identity;
            self.slot_measures_column_intrinsic[slot] =
                self.slot_measures_column_intrinsic[last_cell];
        }
        retired.push(self.children.remove(last_cell));
        self.child_bounds.remove(last_cell);
        self.slot_to_cell.pop();
        self.slot_to_identity.pop();
        self.slot_measures_column_intrinsic.pop();
        self.shift_scrollbar_slots(-1);
    }

    fn set_slot_column_intrinsic(&mut self, slot: usize, enabled: bool) {
        let previous = std::mem::replace(&mut self.slot_measures_column_intrinsic[slot], enabled);
        match (previous, enabled) {
            (false, true) => self.column_intrinsic_cell_count += 1,
            (true, false) => self.column_intrinsic_cell_count -= 1,
            _ => {}
        }
    }

    fn rebuild_slot_maps(&mut self) {
        self.cell_to_slot.clear();
        self.identity_to_slot.clear();
        for (slot, (&cell, identity)) in self
            .slot_to_cell
            .iter()
            .zip(self.slot_to_identity.iter())
            .enumerate()
        {
            self.cell_to_slot.insert(cell, slot);
            self.identity_to_slot.insert(identity.clone(), slot);
        }
    }

    /// Current Cartesian window when the viewport or a structural empty axis
    /// carries reconciliation authority. Only empty windows caused by a
    /// zero-sized physical viewport are transient layout probes.
    fn visible_window(&self) -> Result<Option<GridWindow>, AxisGeometryError> {
        let position = self.layout_position();
        let prepared = if let Some(prepared) = self.prepared_viewport.as_ref().filter(|prepared| {
            prepared.viewport == self.viewport
                && prepared.position == position
                && prepared.rows.same_state(&self.row_snapshot)
                && prepared.columns.same_state(&self.column_snapshot)
        }) {
            prepared.clone()
        } else {
            self.prepare_viewport_at(position, self.viewport)?
        };
        let window = prepared.window;
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.diagnostics.note_window_query(
            self.row_snapshot
                .metric_nodes_visited_for_range(window.predicted.rows)
                .saturating_add(
                    self.column_snapshot
                        .metric_nodes_visited_for_range(window.predicted.columns),
                ),
        );

        let structurally_empty = self.row_snapshot.count() == TableIndex::ZERO
            || self.column_snapshot.count() == TableIndex::ZERO;
        if (window.overscan.rows.is_empty() || window.overscan.columns.is_empty())
            && !structurally_empty
        {
            // An empty visible range carries NO teardown authority. It arises
            // from a degenerate viewport — most often a flex ancestor's
            // natural-size pass re-proposing a fill-axis grid at a bounded
            // extent of 0 (remaining == 0 under an unconstrained main
            // proposal, and a sized-by-parent grid's natural extent is 0).
            // Such probes are routine (every full relayout of a nested fill
            // stack) and transient: the same frame's real pass restores the
            // true viewport. Tearing realized cells down here destroyed every
            // cell's interaction state (hover, tooltip dwell timers, focus)
            // once per frame, minted fresh ElementIds the hover trackers then
            // re-resolved, and the fresh subtrees' dirty marks kept a rebuild
            // loop hot — the live-app half of the "tooltip shows one frame
            // then never again" regression. Keep the realized cells: render
            // culls them while the viewport is degenerate, a later non-empty
            // range recycles the ones that genuinely left. A data change still
            // reprobes retained cells through the source-revision seam.
            return Ok(None);
        }

        Ok(Some(window))
    }

    fn checked_visible_window(&mut self) -> Option<GridWindow> {
        match self.visible_window() {
            Ok(Some(window)) => {
                if self.row_snapshot.count() == TableIndex::ZERO
                    || self.column_snapshot.count() == TableIndex::ZERO
                {
                    self.pinned_identities.clear();
                }
                self.realization_blocked = None;
                if std::mem::take(&mut self.realization_suspended) {
                    self.refresh_cell_bounds();
                }
                Some(window)
            }
            Ok(None) => None,
            Err(error) => {
                self.fail_closed_realization(error);
                None
            }
        }
    }

    /// Cancel transient work and hide retained cells after an exact preflight
    /// rejects the next frame. Retained topology and anchored snapshots remain
    /// available for a later smaller viewport or larger budget.
    pub fn fail_closed_realization(&mut self, error: AxisGeometryError) {
        self.realization_blocked = Some(error);
        self.suspend_realization();
    }

    /// Cancel transient/pinned realization work while a compound owner exposes
    /// its own fail-closed surface.
    pub fn suspend_realization(&mut self) {
        self.realization_suspended = true;
        self.prepared_viewport = None;
        self.pinned_identities.clear();
        self.row_measure_scratch.clear();
        self.pending_row_measurements.clear();
        self.cells_pending_measure.clear();
        self.column_intrinsic_scratch.clear();
        self.pending_column_intrinsic_measurements.clear();
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        self.scrollbar_idle_handle = None;
        self.scrollbar_drag = None;
        let mut scrollbar = self.scrollbar_shared.lock();
        scrollbar.drag_axis = None;
        scrollbar.pending_actions.clear();
        drop(scrollbar);
        self.child_bounds.fill(Rect::ZERO);
    }

    #[must_use]
    pub const fn realization_error(&self) -> Option<AxisGeometryError> {
        self.realization_blocked
    }

    /// Recycle/realize one already-resolved non-degenerate window.
    fn reconcile_visible_window(&mut self, window: GridWindow, ctx: &mut BuildContext) -> bool {
        let recycled = self.recycle_out_of_range(window.overscan, ctx);
        let realized = self.realize_window_delta(window, self.realized_window, ctx);
        self.realized_window = Some(window);
        self.diagnostics.set_realized_cells(self.slot_to_cell.len());
        recycled || realized
    }

    /// Unmount + drop every realized cell whose address left the visible
    /// window. Swap-removes to keep the `cells` / `cell_bounds` /
    /// `slot_to_cell` vectors compact, fixing up `cell_to_slot` for the
    /// swapped-in tail element.
    fn recycle_out_of_range(&mut self, range: CellRange, ctx: &mut BuildContext) -> bool {
        let has_out_of_range = self.slot_to_cell.iter().enumerate().any(|(slot, cell)| {
            !self
                .pinned_identities
                .contains(&self.slot_to_identity[slot])
                && (!range.rows.contains(cell.row) || !range.columns.contains(cell.col))
        });
        if !has_out_of_range {
            return false;
        }

        let (storage, runtime) = self.teardown_conveyance(ctx);
        let mut removed = std::mem::take(&mut self.recycle_scratch);
        removed.clear();
        let realized_before = self.slot_to_cell.len();

        // Process removals in DESCENDING order of slot index so that a lower
        // slot removal doesn't disturb indices we haven't processed yet.
        // INVARIANT: cells occupy [0, slot_to_cell.len()); scrollbar nodes
        // follow. We must NOT use swap_remove on `children` directly — that
        // would swap a SCROLLBAR node into a cell slot. Instead we do a
        // cell-bounded swap: swap with the LAST CELL (slot_to_cell.len()-1)
        // then remove that last cell position.
        // A reverse index walk is stable under the cell-bounded swap/remove:
        // the tail cell swapped into a lower removal slot has already been
        // classified at its former (higher) index.
        for slot in (0..self.slot_to_cell.len()).rev() {
            let cell = self.slot_to_cell[slot];
            if (range.rows.contains(cell.row) && range.columns.contains(cell.col))
                || self
                    .pinned_identities
                    .contains(&self.slot_to_identity[slot])
            {
                continue;
            }
            self.cell_to_slot.remove(&cell);
            self.identity_to_slot.remove(&self.slot_to_identity[slot]);
            self.cells_pending_measure.remove(&cell);

            // The last cell index (strictly within the cell region).
            let last_cell = self.slot_to_cell.len() - 1;
            self.column_intrinsic_cell_count -=
                usize::from(self.slot_measures_column_intrinsic[slot]);
            if slot != last_cell {
                // Move the last cell into `slot` (both in children and maps).
                self.children.swap(slot, last_cell);
                self.child_bounds.swap(slot, last_cell);
                let moved_cell = self.slot_to_cell[last_cell];
                let moved_identity = self.slot_to_identity[last_cell].clone();
                self.cell_to_slot.insert(moved_cell, slot);
                self.identity_to_slot.insert(moved_identity.clone(), slot);
                self.slot_to_cell[slot] = moved_cell;
                self.slot_to_identity[slot] = moved_identity;
                self.slot_measures_column_intrinsic[slot] =
                    self.slot_measures_column_intrinsic[last_cell];
            }
            // Remove the (now-last) cell element. Scrollbar nodes are at
            // indices > last_cell, so they shift left by 1 after this remove.
            removed.push(self.children.remove(last_cell));
            self.child_bounds.remove(last_cell);
            self.slot_to_cell.pop();
            self.slot_to_identity.pop();
            self.slot_measures_column_intrinsic.pop();
            // Scrollbar slots shifted left by 1 because we removed at
            // `last_cell` which is strictly before them.
            self.shift_scrollbar_slots(-1);
        }

        // ONE blessed reconciler walk for the whole recycle batch so the global
        // observable unsubscribe flushes once (audit B8).
        Reconciler::unmount_trees_with_cleanup(
            removed.iter_mut().map(ElementNode::as_mut),
            storage.as_ref(),
            &runtime,
        );
        removed.clear();
        self.recycle_scratch = removed;
        self.diagnostics
            .note_unmounts(realized_before - self.slot_to_cell.len());
        self.diagnostics.set_realized_cells(self.slot_to_cell.len());
        true
    }

    /// Build + mount every cell newly inside the visible window that is not
    /// already realized. Honors a `None` builder result (blank cell) by
    /// skipping it. Built-while-live cells are deep-mounted immediately;
    /// built-before-mount cells remain in `children()` for the reconciler's
    /// normal recursive mount walk.
    fn realize_in_range(
        &mut self,
        row_range: AxisRange,
        col_range: AxisRange,
        ctx: &mut BuildContext,
    ) -> bool {
        let mut realized = false;
        let mut row = row_range.start();
        while row < row_range.end_exclusive() {
            let mut col = col_range.start();
            while col < col_range.end_exclusive() {
                let cell = CellVicinity::new(row, col);
                if self.cell_to_slot.contains_key(&cell) {
                    col = match col.checked_add(1) {
                        Ok(next) => next,
                        Err(_) => break,
                    };
                    continue;
                }
                let Some(built) = (self.builder)(cell) else {
                    col = match col.checked_add(1) {
                        Ok(next) => next,
                        Err(_) => break,
                    };
                    continue;
                };
                let measure_intrinsic = built.measures_column_intrinsic();
                let GridCell {
                    mut identity, view, ..
                } = built;
                if let Some(first_slot) = self.identity_to_slot.get(&identity).copied() {
                    let first = self.slot_to_cell[first_slot];
                    self.diagnostics
                        .note_duplicate(GridIdentityError::Duplicate {
                            identity: identity.clone(),
                            first,
                            duplicate: cell,
                            revision: self.content_update.revision,
                        });
                    identity = GridCellIdentity::duplicate_fallback(
                        &identity,
                        self.content_update.revision,
                        cell,
                        0,
                    );
                }
                let mut node = view.build_any(ctx);
                // No reconcile reaches a retained cell until its content
                // changes, so the marks it is born with are cleared here.
                Reconciler::settle_built_tree(node.as_mut());
                if let Some(mount_ctx) = self.mount_ctx.as_mut() {
                    // Built while live: the reconciler's mount walk already
                    // passed, so deep-mount the cell subtree now.
                    Reconciler::mount_tree(node.as_mut(), mount_ctx);
                }
                // Built before our own mount: the reconciler's normal walk
                // reaches the node through `children()`.

                // Insert at the boundary between cells and scrollbar nodes so
                // the INVARIANT is maintained: cells occupy [0, slot_to_cell.len())
                // and scrollbar nodes always sit after them.
                let slot = self.slot_to_cell.len();
                self.children.insert(slot, node);
                self.child_bounds.insert(slot, Rect::ZERO);
                self.cell_to_slot.insert(cell, slot);
                self.slot_to_cell.push(cell);
                self.identity_to_slot.insert(identity.clone(), slot);
                self.slot_to_identity.push(identity);
                self.slot_measures_column_intrinsic.push(measure_intrinsic);
                self.column_intrinsic_cell_count += usize::from(measure_intrinsic);
                if self.rows.accepts_measurements() {
                    self.cells_pending_measure.insert(cell);
                }
                realized = true;
                self.diagnostics.note_mounts(1);
                // Scrollbar nodes shifted right by one insert; adjust their
                // slot indices so they continue to point at the right element.
                self.shift_scrollbar_slots(1);
                col = match col.checked_add(1) {
                    Ok(next) => next,
                    Err(_) => break,
                };
            }
            row = match row.checked_add(1) {
                Ok(next) => next,
                Err(_) => break,
            };
        }
        self.diagnostics.set_realized_cells(self.slot_to_cell.len());
        realized
    }

    /// Probe only the part of `window` that was outside the previously
    /// reconciled Cartesian window. The overlap already has either a retained
    /// node or a remembered blank result, so revisiting it would add one hash
    /// lookup per visible cell and would repeatedly invoke sparse builders.
    fn realize_window_delta(
        &mut self,
        window: GridWindow,
        previous: Option<GridWindow>,
        ctx: &mut BuildContext,
    ) -> bool {
        let Some(previous) = previous else {
            return self.realize_in_range(window.overscan.rows, window.overscan.columns, ctx);
        };
        let Some(overlap_rows) = window.overscan.rows.intersection(previous.overscan.rows) else {
            return self.realize_in_range(window.overscan.rows, window.overscan.columns, ctx);
        };
        let Some(overlap_cols) = window
            .overscan
            .columns
            .intersection(previous.overscan.columns)
        else {
            return self.realize_in_range(window.overscan.rows, window.overscan.columns, ctx);
        };
        if overlap_rows.is_empty() || overlap_cols.is_empty() {
            return self.realize_in_range(window.overscan.rows, window.overscan.columns, ctx);
        }

        let mut realized = false;

        // New rows above and below the overlap span the full new column range.
        if window.overscan.rows.start() < overlap_rows.start() {
            realized |= self.realize_in_range(
                AxisRange::new(window.overscan.rows.start(), overlap_rows.start()).unwrap(),
                window.overscan.columns,
                ctx,
            );
        }
        if overlap_rows.end_exclusive() < window.overscan.rows.end_exclusive() {
            realized |= self.realize_in_range(
                AxisRange::new(
                    overlap_rows.end_exclusive(),
                    window.overscan.rows.end_exclusive(),
                )
                .unwrap(),
                window.overscan.columns,
                ctx,
            );
        }

        // For rows retained by both windows, only the entering left/right
        // column bands remain. Keeping these bands on the overlap rows avoids
        // probing corner cells twice.
        if window.overscan.columns.start() < overlap_cols.start() {
            realized |= self.realize_in_range(
                overlap_rows,
                AxisRange::new(window.overscan.columns.start(), overlap_cols.start()).unwrap(),
                ctx,
            );
        }
        if overlap_cols.end_exclusive() < window.overscan.columns.end_exclusive() {
            realized |= self.realize_in_range(
                overlap_rows,
                AxisRange::new(
                    overlap_cols.end_exclusive(),
                    window.overscan.columns.end_exclusive(),
                )
                .unwrap(),
                ctx,
            );
        }
        realized
    }

    /// Recompute each realized cell from bounded distances relative to the
    /// logical anchor. No global cumulative `f32` coordinate is formed.
    fn refresh_cell_bounds(&mut self) {
        let row_snapshot = &self.row_snapshot;
        let column_snapshot = &self.column_snapshot;
        let layout_position = self.layout_position();
        let row_anchor = layout_position.rows;
        let column_anchor = layout_position.columns;
        let row_displacement = self.viewport_state.local_displacement.y;
        let column_displacement = self.viewport_state.local_displacement.x;
        self.row_bounds_cache
            .prepare(row_snapshot, row_anchor, row_displacement);
        self.column_bounds_cache
            .prepare(column_snapshot, column_anchor, column_displacement);
        for (slot, &cell) in self.slot_to_cell.iter().enumerate() {
            let Some((x, w)) =
                self.column_bounds_cache
                    .geometry(column_snapshot, cell.col, column_displacement)
            else {
                continue;
            };
            let Some((y, h)) =
                self.row_bounds_cache
                    .geometry(row_snapshot, cell.row, row_displacement)
            else {
                continue;
            };
            if let Some(bounds) = self.child_bounds.get_mut(slot) {
                *bounds = Rect::from_xywh(x, y, w, h);
            }
        }
    }

    /// Storage + runtime conveyance for cell teardown, computed once per batch
    /// and handed to the reconciler-cleanup walks so the pair can never drift.
    fn teardown_conveyance(
        &self,
        ctx: &BuildContext,
    ) -> (Option<Arc<RwLock<StateStorage>>>, RuntimeContext) {
        let storage = ctx.state_storage().or(self.state_storage.as_ref()).cloned();
        let runtime = ctx
            .runtime_context()
            .cloned()
            .or_else(|| {
                self.mount_ctx
                    .as_ref()
                    .map(|mount| mount.runtime_context().clone())
            })
            .unwrap_or_else(|| RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle()));
        (storage, runtime)
    }

    /// Shift all live scrollbar slot indices by `delta`.
    ///
    /// Called after cell insertions (+1 per insert) or removals (-1 per
    /// remove from the cell region) so scrollbar slots always point at the
    /// correct `children` index.
    #[inline]
    fn shift_scrollbar_slots(&mut self, delta: isize) {
        if delta == 0 {
            return;
        }
        if let Some(slot) = self.v_scrollbar_slot.as_mut() {
            *slot = usize::try_from(
                isize::try_from(*slot)
                    .unwrap_or(isize::MAX)
                    .saturating_add(delta),
            )
            .unwrap_or(0);
        }
        if let Some(slot) = self.h_scrollbar_slot.as_mut() {
            *slot = usize::try_from(
                isize::try_from(*slot)
                    .unwrap_or(isize::MAX)
                    .saturating_add(delta),
            )
            .unwrap_or(0);
        }
    }

    /// Lay out every realized cell. Measured rows use a tight box. Unknown rows
    /// first measure every realized column at tight width and unbounded height,
    /// resolve the row to the maximum natural height, then restretch every cell
    /// to that shared height. Extent deltas above the viewport are folded into
    /// one scroll-anchor correction so content does not jump.
    fn layout_cells(&mut self, ctx: &mut LayoutCtx) {
        self.row_measure_scratch.clear();
        self.pending_row_measurements.clear();
        self.column_intrinsic_scratch.clear();
        self.pending_column_intrinsic_measurements.clear();
        let column_snapshot = self.column_snapshot.clone();
        let mut row_snapshot = self.row_snapshot.clone();
        let mut cell_layouts = 0_usize;
        // Cell layout never mutates the slot map, so copy each tiny vicinity
        // before borrowing the parallel child vector. This avoids rebuilding
        // an O(realized-cells) address snapshot on every scroll layout.
        for slot in 0..self.slot_to_cell.len() {
            let cell = self.slot_to_cell[slot];
            let row_index = cell.row;
            let Some(col_width) = snapshot_extent_f32(&column_snapshot, cell.col) else {
                continue;
            };
            let row_known = row_snapshot.is_measured(row_index);
            let Some(node) = self.children.get_mut(slot) else {
                continue;
            };

            let needs_natural_measure = !row_known
                || (self.rows.accepts_measurements() && self.cells_pending_measure.contains(&cell));
            if !needs_natural_measure {
                let Some(row_height) = snapshot_extent_f32(&row_snapshot, cell.row) else {
                    continue;
                };
                ctx.layout_child(
                    node,
                    BoxConstraints::tight(Size::new(col_width, row_height)),
                    true,
                );
                cell_layouts += 1;
            } else {
                // Estimate → measure: natural height, tight width. The
                // estimate selects the virtualization window; it is not a cap
                // on cell content.
                let constraints = BoxConstraints::new(
                    Size::new(col_width, 0.0),
                    Size::new(col_width, f32::INFINITY),
                );
                let measured = ctx.layout_child(node, constraints, true).height;
                cell_layouts += 1;
                let prior_height = if row_known {
                    let Some(height) = snapshot_extent_f32(&row_snapshot, cell.row) else {
                        continue;
                    };
                    height
                } else {
                    f32::MIN_POSITIVE
                };
                self.row_measure_scratch
                    .entry(cell.row)
                    .and_modify(|pending| pending.max_height = pending.max_height.max(measured))
                    .or_insert(PendingRowMeasurement {
                        max_height: prior_height.max(measured).max(f32::MIN_POSITIVE),
                    });
            }
        }

        let mut measurements: Vec<_> = self
            .row_measure_scratch
            .iter()
            .map(|(&row, pending)| AxisMeasurement {
                index: row,
                extent: f64::from(pending.max_height.max(f32::MIN_POSITIVE)),
            })
            .collect();
        measurements.sort_unstable_by_key(|measurement| measurement.index);
        self.pending_row_measurements
            .extend(measurements.iter().copied());
        let mut published_measurements = measurements.is_empty();
        if self.row_measurement_ownership == RowMeasurementOwnership::Grid
            && !measurements.is_empty()
            && let Ok(update) =
                row_snapshot.applying_measurements(self.viewport_state.position.rows, &measurements)
        {
            let corrected_anchor = update.corrected_anchor;
            if self.rows.publish(update.extents).is_ok() {
                published_measurements = true;
                row_snapshot = self.rows.snapshot();
                self.row_snapshot = row_snapshot.clone();
                self.viewport_state.position.rows = corrected_anchor;
            }
        }

        // The natural-size probes above can return different heights. Cell
        // backgrounds, hit bounds, and fill-style descendants must all see the
        // single resolved row height in this same frame.
        for slot in 0..self.slot_to_cell.len() {
            let cell = self.slot_to_cell[slot];
            if !self.row_measure_scratch.contains_key(&cell.row) {
                continue;
            }
            let Some(col_width) = snapshot_extent_f32(&column_snapshot, cell.col) else {
                continue;
            };
            let Some(row_height) = snapshot_extent_f32(&row_snapshot, cell.row) else {
                continue;
            };
            if let Some(node) = self.children.get_mut(slot) {
                ctx.layout_child(
                    node,
                    BoxConstraints::tight(Size::new(col_width, row_height)),
                    true,
                );
                cell_layouts += 1;
            }
        }
        self.diagnostics.note_cell_layouts(cell_layouts);
        self.row_measure_scratch.clear();
        if published_measurements {
            self.cells_pending_measure.clear();
        }

        self.collect_column_intrinsic_measurements(&row_snapshot);
    }

    fn collect_column_intrinsic_measurements(&mut self, rows: &AxisExtentSnapshot) {
        if self.column_intrinsic_cell_count == 0 {
            return;
        }
        debug_assert_eq!(
            self.slot_measures_column_intrinsic.len(),
            self.slot_to_cell.len(),
        );
        for slot in 0..self.slot_to_cell.len() {
            if !self.slot_measures_column_intrinsic[slot] {
                continue;
            }
            let cell = self.slot_to_cell[slot];
            let Some(row_height) = snapshot_extent_f32(rows, cell.row) else {
                continue;
            };
            let extent = self.children[slot].max_intrinsic_width(row_height);
            if !extent.is_finite() || extent <= 0.0 {
                continue;
            }
            self.column_intrinsic_scratch
                .entry(cell.col)
                .and_modify(|maximum| *maximum = maximum.max(extent))
                .or_insert(extent);
        }
        self.pending_column_intrinsic_measurements.extend(
            self.column_intrinsic_scratch
                .iter()
                .map(|(&index, &extent)| AxisMeasurement {
                    index,
                    extent: f64::from(extent),
                }),
        );
        self.pending_column_intrinsic_measurements
            .sort_unstable_by_key(|measurement| measurement.index);
    }

    fn axis_overflows(snapshot: &AxisExtentSnapshot, viewport_extent: f32) -> bool {
        snapshot
            .estimated_total()
            .is_ok_and(|total| total > f64::from(viewport_extent) + 0.5)
    }

    fn advance_axis(
        snapshot: &AxisExtentSnapshot,
        position: AxisPosition,
        mut local_displacement: f32,
        mut delta: f32,
        viewport_extent: f32,
        physics: ScrollPhysics,
        allows_overscroll: bool,
    ) -> (AxisPosition, f32, f32) {
        let original_position = position;
        let original_local = local_displacement;
        if local_displacement != 0.0 && delta.signum() != local_displacement.signum() {
            let recovery = delta.abs().min(local_displacement.abs());
            local_displacement -= local_displacement.signum() * recovery;
            delta -= delta.signum() * recovery;
        }
        let candidate = snapshot
            .advance(position, f64::from(delta))
            .unwrap_or(position);
        let legal =
            Self::clamp_axis_position(snapshot, candidate, viewport_extent).unwrap_or(position);
        let legal_applied = Self::signed_distance(snapshot, position, legal)
            .ok()
            .and_then(checked_local_f32)
            .unwrap_or(0.0);
        let remainder = delta - legal_applied;
        if allows_overscroll && remainder != 0.0 {
            let cap = physics.max_overscroll.max(0.0);
            let pulling_further =
                local_displacement == 0.0 || local_displacement.signum() == remainder.signum();
            let resistance = if pulling_further && cap > 0.0 {
                (1.0 - local_displacement.abs() / cap).clamp(0.0, 1.0)
            } else {
                1.0
            };
            local_displacement = (local_displacement + remainder * resistance).clamp(-cap, cap);
        }
        let applied = Self::signed_distance(snapshot, original_position, legal)
            .ok()
            .and_then(checked_local_f32)
            .unwrap_or(0.0)
            + local_displacement
            - original_local;
        (legal, local_displacement, applied)
    }

    fn remaining_axis_distance(
        snapshot: &AxisExtentSnapshot,
        position: AxisPosition,
        viewport_extent: f32,
        delta: f32,
    ) -> f64 {
        let maximum = Self::maximum_position(snapshot, viewport_extent).unwrap_or(position);
        if delta > 0.0 {
            Self::signed_distance(snapshot, position, maximum)
                .unwrap_or(0.0)
                .max(0.0)
        } else if delta < 0.0 {
            Self::signed_distance(snapshot, AxisPosition::START, position)
                .unwrap_or(0.0)
                .max(0.0)
        } else {
            0.0
        }
    }

    fn axis_accepts_displacement(query: AxisDisplacementQuery<'_>) -> bool {
        let AxisDisplacementQuery {
            snapshot,
            position,
            local_displacement,
            displacement,
            viewport_extent,
            viewport_is_bounded,
            allows_overscroll,
            overscroll_cap,
        } = query;
        if !viewport_is_bounded || displacement == 0.0 {
            return false;
        }
        if local_displacement != 0.0 && displacement.signum() != local_displacement.signum() {
            return true;
        }
        if Self::remaining_axis_distance(snapshot, position, viewport_extent, displacement)
            > f64::from(f32::EPSILON)
        {
            return true;
        }
        allows_overscroll && local_displacement.abs() < overscroll_cap.max(0.0)
    }

    fn smooth_wheel_outcome(
        &mut self,
        input: ScrollInput,
        dx: f32,
        dy: f32,
        owns_sample: bool,
        physics: ScrollPhysics,
    ) -> Option<EventOutcome> {
        if !physics.smooth_wheel
            || input.source != crate::input::ScrollSource::Wheel
            || !matches!(input.phase, crate::input::TouchPhase::Moved)
        {
            return None;
        }
        let animation = self
            .momentum
            .resolved_wheel_animation(self.current_animation_policy)?;
        let displacement_x = -dx;
        let displacement_y = -dy;
        let active = self.momentum.add_wheel_displacement(
            displacement_x,
            displacement_y,
            Self::remaining_axis_distance(
                &self.column_snapshot,
                self.viewport_state.position.columns,
                self.viewport.width,
                displacement_x,
            ),
            Self::remaining_axis_distance(
                &self.row_snapshot,
                self.viewport_state.position.rows,
                self.viewport.height,
                displacement_y,
            ),
            animation,
        );
        self.refresh_momentum_ticker();
        Some(if active {
            self.note_scroll_change();
            EventOutcome::redraw()
        } else if owns_sample {
            EventOutcome::handled()
        } else {
            EventOutcome::ignored()
        })
    }

    fn apply_scroll(&mut self, input: ScrollInput, now: Instant) -> EventOutcome {
        if self.scrollbar_drag.is_some()
            && !matches!(input.phase, crate::input::TouchPhase::Cancelled)
        {
            return EventOutcome::handled();
        }
        self.last_frame_time = now;
        let physics = *self.momentum.physics();
        let allows_overscroll =
            physics.rubber_band && input.source == crate::input::ScrollSource::Trackpad;
        if matches!(
            input.phase,
            crate::input::TouchPhase::Started
                | crate::input::TouchPhase::Ended
                | crate::input::TouchPhase::Cancelled
        ) {
            self.precise_delta_bank.reset();
        }
        let accept_x = Self::axis_accepts_displacement(AxisDisplacementQuery {
            snapshot: &self.column_snapshot,
            position: self.viewport_state.position.columns,
            local_displacement: self.viewport_state.local_displacement.x,
            displacement: -input.dx,
            viewport_extent: self.viewport.width,
            viewport_is_bounded: self.last_layout_bounded_width,
            allows_overscroll,
            overscroll_cap: physics.max_overscroll,
        });
        let accept_y = Self::axis_accepts_displacement(AxisDisplacementQuery {
            snapshot: &self.row_snapshot,
            position: self.viewport_state.position.rows,
            local_displacement: self.viewport_state.local_displacement.y,
            displacement: -input.dy,
            viewport_extent: self.viewport.height,
            viewport_is_bounded: self.last_layout_bounded_height,
            allows_overscroll,
            overscroll_cap: physics.max_overscroll,
        });
        let banked = self
            .precise_delta_bank
            .apply_filtered(input.dx, input.dy, accept_x, accept_y);
        let (dx, dy) = (banked.dx, banked.dy);
        if let Some(outcome) = self.smooth_wheel_outcome(input, dx, dy, banked.owns_sample, physics)
        {
            return outcome;
        }

        match input.phase {
            crate::input::TouchPhase::Started => self.momentum.cancel(),
            crate::input::TouchPhase::Moved => {
                self.momentum.interrupt_animated_motion();
            }
            crate::input::TouchPhase::Ended => {}
            crate::input::TouchPhase::Cancelled => self.momentum.cancel(),
        }
        let previous = self.viewport_state;
        let (columns, local_x, applied_x) = Self::advance_axis(
            &self.column_snapshot,
            self.viewport_state.position.columns,
            self.viewport_state.local_displacement.x,
            -dx,
            self.viewport.width,
            physics,
            allows_overscroll,
        );
        let (rows, local_y, applied_y) = Self::advance_axis(
            &self.row_snapshot,
            self.viewport_state.position.rows,
            self.viewport_state.local_displacement.y,
            -dy,
            self.viewport.height,
            physics,
            allows_overscroll,
        );
        self.viewport_state.position = GridPosition { rows, columns };
        self.viewport_state.local_displacement = Point::new(local_x, local_y);
        if matches!(input.phase, crate::input::TouchPhase::Cancelled) {
            self.viewport_state.local_displacement = Point::ZERO;
        }
        self.momentum
            .note_displacement(applied_x, applied_y, input.phase, input.source, now);
        if allows_overscroll
            && matches!(input.phase, crate::input::TouchPhase::Ended)
            && self.viewport_state.local_displacement != Point::ZERO
            && !self.momentum.is_decaying()
        {
            if let Some(animation) = physics
                .spring_back_animation()
                .resolve(self.current_animation_policy, AnimationChannel::Motion)
            {
                self.momentum.animate_displacement(
                    ScrollOffset::new(
                        -self.viewport_state.local_displacement.x,
                        -self.viewport_state.local_displacement.y,
                    ),
                    animation,
                );
            } else {
                self.momentum.cancel();
                self.viewport_state.local_displacement = Point::ZERO;
            }
        }
        self.refresh_momentum_ticker();
        if self.viewport_state == previous {
            return if banked.owns_sample {
                EventOutcome::handled()
            } else {
                EventOutcome::ignored()
            };
        }
        self.prepared_viewport = None;
        self.refresh_cell_bounds();
        self.note_scroll_change();
        EventOutcome::layout().with_layout_target(self.id)
    }

    fn consume_momentum_updates(&mut self, now: Instant) {
        self.momentum.promote_pending_if_expired(now);
        if self.scrollbar_drag.is_some() {
            let _ = self.momentum.take_displacement_updates();
            self.refresh_momentum_ticker();
            return;
        }
        let previous = self.viewport_state;
        let updates = self.momentum.take_displacement_updates();
        let mut hit_bounded_edge = false;
        if let Some(delta) = updates.x {
            let (position, local, applied) = Self::advance_axis(
                &self.column_snapshot,
                self.viewport_state.position.columns,
                self.viewport_state.local_displacement.x,
                delta,
                self.viewport.width,
                self.physics,
                self.physics.rubber_band,
            );
            self.viewport_state.position.columns = position;
            self.viewport_state.local_displacement.x = local;
            hit_bounded_edge |= !self.physics.rubber_band && (applied - delta).abs() > f32::EPSILON;
        }
        if let Some(delta) = updates.y {
            let (position, local, applied) = Self::advance_axis(
                &self.row_snapshot,
                self.viewport_state.position.rows,
                self.viewport_state.local_displacement.y,
                delta,
                self.viewport.height,
                self.physics,
                self.physics.rubber_band,
            );
            self.viewport_state.position.rows = position;
            self.viewport_state.local_displacement.y = local;
            hit_bounded_edge |= !self.physics.rubber_band && (applied - delta).abs() > f32::EPSILON;
        }
        if hit_bounded_edge {
            self.momentum.cancel();
        }
        if self.viewport_state != previous {
            self.prepared_viewport = None;
            self.last_frame_time = now;
            self.note_scroll_change();
        }
        self.refresh_momentum_ticker();
    }

    fn spring_back_if_decay_crossed_edge(&mut self) {
        if self.viewport_state.local_displacement == Point::ZERO || !self.momentum.is_decaying() {
            return;
        }
        if let Some(animation) = self
            .physics
            .spring_back_animation()
            .resolve(self.current_animation_policy, AnimationChannel::Motion)
        {
            self.momentum.animate_displacement(
                ScrollOffset::new(
                    -self.viewport_state.local_displacement.x,
                    -self.viewport_state.local_displacement.y,
                ),
                animation,
            );
        } else {
            self.momentum.cancel();
            self.viewport_state.local_displacement = Point::ZERO;
        }
        self.refresh_momentum_ticker();
    }

    /// Resume or pause the momentum keep-alive registration to mirror
    /// [`MomentumState::is_active`].
    ///
    /// The registration is a Layout-lane registration on this grid (PERF-06).
    /// Each firing attributes a grid layout so `consume_momentum_updates` can
    /// drain the next offset batch. The first momentum run of a mounted grid
    /// creates it, because registering wakes the host; later runs resume the
    /// same registration, and it stays paused between runs.
    fn refresh_momentum_ticker(&mut self) {
        if let Some(registration) = self.momentum_ticker.as_ref() {
            if self.momentum.is_active() {
                if !registration.is_active() {
                    registration.resume();
                }
            } else {
                registration.pause();
            }
        } else if self.momentum.is_active()
            && let Some(mount_ctx) = self.mount_ctx.as_ref()
        {
            let registration = mount_ctx.scheduler().on_frame(
                Lane::Layout,
                Activity::Essential,
                Some(self.id),
                |_| ControlFlow::Continue,
            );
            self.momentum_ticker = Some(registration);
        }
    }

    /// Resolve current scrollbar opacity from the policy and animator.
    fn scrollbar_opacity_now(&self) -> f32 {
        match self.scrollbar_visibility {
            ScrollbarVisibility::Always => 1.0,
            ScrollbarVisibility::Auto => self.scrollbar_opacity.value().clamp(0.0, 1.0),
            ScrollbarVisibility::Hidden => 0.0,
        }
    }

    /// Mirror animated scrollbar values into the shared struct.
    fn mirror_animated_scrollbar_visuals(&self) {
        let opacity = self.scrollbar_opacity_now();
        let strip_thickness = self
            .scrollbar_strip_thickness
            .value()
            .clamp(0.0, self.scrollbar_style.thickness_expanded);
        let track_alpha = self.scrollbar_track_alpha.value().clamp(0.0, 1.0);
        let mut shared = self.scrollbar_shared.lock();
        shared.opacity = opacity;
        shared.strip_thickness = strip_thickness;
        shared.track_alpha = track_alpha;
    }

    fn current_scrollbar_metrics(&self) -> (ScrollbarAxisMetrics, ScrollbarAxisMetrics) {
        (
            anchored_scrollbar_metrics(
                &self.column_snapshot,
                self.viewport_state.position.columns,
                self.last_layout_bounded_width,
                self.viewport.width,
            ),
            anchored_scrollbar_metrics(
                &self.row_snapshot,
                self.viewport_state.position.rows,
                self.last_layout_bounded_height,
                self.viewport.height,
            ),
        )
    }

    fn sync_scrollbar_metrics(&self) {
        let (horizontal, vertical) = self.current_scrollbar_metrics();
        let mut shared = self.scrollbar_shared.lock();
        shared.horizontal = horizontal;
        shared.vertical = vertical;
    }

    /// Mirror live scroll state into `scrollbar_shared`.
    fn sync_shared_state(&self) {
        let (horizontal, vertical) = self.current_scrollbar_metrics();
        let mut shared = self.scrollbar_shared.lock();
        shared.horizontal = horizontal;
        shared.vertical = vertical;
        shared.visibility = self.scrollbar_visibility;
        shared.direction = ScrollDirection::Both;
        if shared.style != self.scrollbar_style {
            shared.style = self.scrollbar_style.clone();
        }
        drop(shared);
        self.mirror_animated_scrollbar_visuals();
    }

    /// Pulse the scrollbar to opacity 1.0 and move the idle-fade deadline,
    /// re-aiming the one idle-fade registration. Honors [`AnimationPolicy`]
    /// via `current_animation_policy`.
    fn note_scroll_change(&mut self) {
        if matches!(
            self.scrollbar_visibility,
            ScrollbarVisibility::Hidden | ScrollbarVisibility::Always
        ) {
            return;
        }
        let deadline = self.last_frame_time + SCROLLBAR_IDLE_DELAY;
        {
            let mut shared = self.scrollbar_shared.lock();
            shared.idle_fade_pending = false;
            shared.idle_fade_deadline = Some(deadline);
        }
        if let Some(handle) = &self.scrollbar_idle_handle {
            handle.resume_at(deadline);
        } else {
            self.scrollbar_idle_handle = self.arm_scrollbar_idle_fade(deadline);
        }
        let target = *self.scrollbar_opacity.target();
        if (target - 1.0).abs() > f32::EPSILON {
            self.scrollbar_opacity.set_target(
                1.0,
                AnimationSpec::ease_out(SCROLLBAR_FADE_IN)
                    .resolve(self.current_animation_policy, AnimationChannel::Opacity),
            );
        }
    }

    /// Per-layout scrollbar-fade tick.
    fn tick_scrollbar_fade(&mut self) {
        if matches!(self.scrollbar_visibility, ScrollbarVisibility::Hidden) {
            self.scrollbar_idle_handle = None;
            let mut shared = self.scrollbar_shared.lock();
            shared.idle_fade_pending = false;
            shared.idle_fade_deadline = None;
            return;
        }
        let opacity_skip = matches!(self.scrollbar_visibility, ScrollbarVisibility::Always);
        let (hover_active, drag_active, idle_fade_pending) = {
            let mut shared = self.scrollbar_shared.lock();
            let pending = std::mem::take(&mut shared.idle_fade_pending);
            (
                shared.hover_axis.is_some(),
                shared.drag_axis.is_some(),
                pending,
            )
        };
        let hold_open = hover_active || drag_active;
        let policy = self.current_animation_policy;

        if !opacity_skip {
            if hold_open {
                // Show the bar at once, unmarked: the layout that sees the
                // hover belongs to the frame that shows it, and repaints the
                // grid (see ScrollView's `tick_scrollbar_fade`).
                self.scrollbar_idle_handle = None;
                self.scrollbar_shared.lock().idle_fade_deadline = None;
                let target = *self.scrollbar_opacity.target();
                if (target - 1.0).abs() > f32::EPSILON || self.scrollbar_opacity.is_animating() {
                    self.scrollbar_opacity.settle_unnotified(1.0);
                }
            } else if idle_fade_pending {
                self.scrollbar_idle_handle = None;
                if *self.scrollbar_opacity.target() > 0.0 {
                    self.scrollbar_opacity.set_target(
                        0.0,
                        AnimationSpec::ease_out(SCROLLBAR_FADE_OUT)
                            .resolve(policy, AnimationChannel::Opacity),
                    );
                }
            } else if self.scrollbar_idle_handle.is_none() && *self.scrollbar_opacity.target() > 0.0
            {
                let deadline = self.last_frame_time + SCROLLBAR_IDLE_DELAY;
                self.scrollbar_shared.lock().idle_fade_deadline = Some(deadline);
                self.scrollbar_idle_handle = self.arm_scrollbar_idle_fade(deadline);
            }
        }

        // The strip widens and the track lights at once on hover, and both
        // ease back when the pointer leaves.
        let (target_thickness, target_track_alpha) = if hold_open {
            (self.scrollbar_style.thickness_expanded, 1.0_f32)
        } else {
            (self.scrollbar_style.thickness, 0.0_f32)
        };
        let strip_moves =
            (*self.scrollbar_strip_thickness.target() - target_thickness).abs() > f32::EPSILON;
        let track_moves =
            (*self.scrollbar_track_alpha.target() - target_track_alpha).abs() > f32::EPSILON;
        if hold_open {
            if strip_moves {
                self.scrollbar_strip_thickness
                    .settle_unnotified(target_thickness);
            }
            if track_moves {
                self.scrollbar_track_alpha
                    .settle_unnotified(target_track_alpha);
            }
        } else {
            if strip_moves {
                self.scrollbar_strip_thickness.set_target(
                    target_thickness,
                    AnimationSpec::ease_out(SCROLLBAR_EXPAND_OUT)
                        .resolve(policy, AnimationChannel::Layout),
                );
            }
            if track_moves {
                self.scrollbar_track_alpha.set_target(
                    target_track_alpha,
                    AnimationSpec::ease_out(SCROLLBAR_EXPAND_OUT)
                        .resolve(policy, AnimationChannel::Opacity),
                );
            }
        }
    }

    /// Arm the idle fade as a Layout-lane deadline registration targeted at
    /// this grid (PERF-07). It follows the shared, movable deadline.
    fn arm_scrollbar_idle_fade(&self, deadline: Instant) -> Option<FrameRegistration> {
        let mount_ctx = self.mount_ctx.as_ref()?;
        let shared = Arc::clone(&self.scrollbar_shared);
        let registration = mount_ctx.scheduler().on_frame(
            Lane::Layout,
            Activity::Essential,
            Some(self.id),
            move |info| {
                let mut state = shared.lock();
                match state.idle_fade_deadline {
                    None => ControlFlow::Break,
                    Some(deadline) if deadline > info.now => ControlFlow::WaitUntil(deadline),
                    Some(_) => {
                        state.idle_fade_deadline = None;
                        state.idle_fade_pending = true;
                        ControlFlow::Break
                    }
                }
            },
        );
        registration.resume_at(deadline);
        Some(registration)
    }

    /// Apply any pending scrollbar action recorded since the last layout.
    fn apply_pending_scrollbar_action(&mut self) {
        let actions = self.scrollbar_shared.lock().take_actions();
        if actions.is_empty() {
            return;
        }
        for action in actions {
            match action {
                ScrollbarPendingAction::BeginDrag { axis } => {
                    self.momentum.cancel();
                    self.refresh_momentum_ticker();
                    self.scrollbar_drag = Some(axis);
                    self.scrollbar_shared.lock().drag_axis = Some(axis);
                    self.note_scroll_change();
                }
                ScrollbarPendingAction::SetFraction { axis, fraction } => {
                    if self.scrollbar_shared.lock().drag_axis != Some(axis) {
                        self.momentum.cancel();
                        self.refresh_momentum_ticker();
                        self.scrollbar_drag = Some(axis);
                        self.scrollbar_shared.lock().drag_axis = Some(axis);
                    }
                    match axis {
                        Axis::Vertical => {
                            if let Ok(position) = self.row_snapshot.position_at_scroll_fraction(
                                fraction,
                                f64::from(self.viewport.height),
                            ) {
                                self.viewport_state.position.rows = position;
                                self.viewport_state.local_displacement.y = 0.0;
                            }
                        }
                        Axis::Horizontal => {
                            if let Ok(position) = self.column_snapshot.position_at_scroll_fraction(
                                fraction,
                                f64::from(self.viewport.width),
                            ) {
                                self.viewport_state.position.columns = position;
                                self.viewport_state.local_displacement.x = 0.0;
                            }
                        }
                    }
                    self.prepared_viewport = None;
                    self.refresh_cell_bounds();
                    self.note_scroll_change();
                }
                ScrollbarPendingAction::PageStep { axis, direction } => {
                    self.momentum.cancel();
                    self.refresh_momentum_ticker();
                    let dir = f32::from(direction.signum() as i8);
                    match axis {
                        Axis::Vertical => {
                            let page = self.viewport.height.max(1.0);
                            let (position, _, _) = Self::advance_axis(
                                &self.row_snapshot,
                                self.viewport_state.position.rows,
                                0.0,
                                dir * page,
                                self.viewport.height,
                                self.physics,
                                false,
                            );
                            self.viewport_state.position.rows = position;
                        }
                        Axis::Horizontal => {
                            let page = self.viewport.width.max(1.0);
                            let (position, _, _) = Self::advance_axis(
                                &self.column_snapshot,
                                self.viewport_state.position.columns,
                                0.0,
                                dir * page,
                                self.viewport.width,
                                self.physics,
                                false,
                            );
                            self.viewport_state.position.columns = position;
                        }
                    }
                    self.prepared_viewport = None;
                    self.refresh_cell_bounds();
                    self.note_scroll_change();
                }
                ScrollbarPendingAction::EndDrag { axis } => {
                    if self.scrollbar_drag == Some(axis) {
                        self.scrollbar_drag = None;
                    }
                    let mut shared = self.scrollbar_shared.lock();
                    if shared.drag_axis == Some(axis) {
                        shared.drag_axis = None;
                    }
                }
            }
        }
        self.sync_scrollbar_metrics();
    }

    /// Add or remove scrollbar children to match current overflow + visibility policy.
    /// Releases a removed bar's hover and drag hold; with no bar left it
    /// parks the scrollbar visuals at rest, and when the removed bar held
    /// the bars open and another bar is left, it ticks the fade again so
    /// the survivor collapses as after a `MouseLeft`.
    fn reconcile_scrollbar_children(&mut self, ctx: &mut LayoutCtx) {
        let auto = matches!(self.scrollbar_visibility, ScrollbarVisibility::Auto);
        // An unbounded axis is commonly a parent's natural-size probe, not an
        // authoritative overflow decision. Preserve an existing inert Auto bar
        // until the bounded restretch rather than unmounting it mid-session.
        let want_v = if auto && !self.last_layout_bounded_height {
            self.v_scrollbar_slot.is_some()
        } else {
            self.scrollbar_wants_vertical()
        };
        let want_h = if auto && !self.last_layout_bounded_width {
            self.h_scrollbar_slot.is_some()
        } else {
            self.scrollbar_wants_horizontal()
        };
        let lifecycle_ctx = ctx.lifecycle_context();
        let had_bar = self.v_scrollbar_slot.is_some() || self.h_scrollbar_slot.is_some();
        let mut released_hold = false;

        if !want_v && let Some(slot) = self.v_scrollbar_slot.take() {
            released_hold |= self.remove_scrollbar_at(slot, Axis::Vertical, &lifecycle_ctx);
        }
        if !want_h && let Some(slot) = self.h_scrollbar_slot.take() {
            released_hold |= self.remove_scrollbar_at(slot, Axis::Horizontal, &lifecycle_ctx);
        }
        if had_bar && self.v_scrollbar_slot.is_none() && self.h_scrollbar_slot.is_none() {
            // No bar is left to paint the scrollbar visuals. Park them at
            // rest now instead of running a collapse, idle fade and fade-out
            // that draw nothing, so a bar mounted later starts unlit and
            // collapsed, as a fresh build does.
            self.rest_scrollbar_visuals();
        } else if released_hold {
            // The removed bar held the remaining one open. Tick again so it
            // collapses and arms its idle fade, as a `MouseLeft` would.
            self.tick_scrollbar_fade();
        }
        if want_v && self.v_scrollbar_slot.is_none() {
            self.v_scrollbar_slot = Some(self.add_scrollbar(ScrollbarOrientation::Vertical));
        }
        if want_h && self.h_scrollbar_slot.is_none() {
            self.h_scrollbar_slot = Some(self.add_scrollbar(ScrollbarOrientation::Horizontal));
        }
    }

    fn scrollbar_wants_vertical(&self) -> bool {
        if matches!(self.scrollbar_visibility, ScrollbarVisibility::Hidden) {
            return false;
        }
        matches!(self.scrollbar_visibility, ScrollbarVisibility::Always)
            || Self::axis_overflows(&self.row_snapshot, self.viewport.height)
    }

    fn scrollbar_wants_horizontal(&self) -> bool {
        if matches!(self.scrollbar_visibility, ScrollbarVisibility::Hidden) {
            return false;
        }
        matches!(self.scrollbar_visibility, ScrollbarVisibility::Always)
            || Self::axis_overflows(&self.column_snapshot, self.viewport.width)
    }

    fn add_scrollbar(&mut self, orientation: ScrollbarOrientation) -> usize {
        let id = match orientation {
            ScrollbarOrientation::Vertical => self.v_scrollbar_id,
            ScrollbarOrientation::Horizontal => self.h_scrollbar_id,
        };
        let element =
            ScrollbarElement::with_id(orientation, Arc::clone(&self.scrollbar_shared), id);
        let mut node = ElementNode::new(element);
        if let Some(mount_ctx) = self.mount_ctx.as_mut() {
            Reconciler::mount_tree(node.as_mut(), mount_ctx);
        }
        // Removal released this axis's drag, but a sizing pass can remove
        // the bar and a later pass of the same layout restore it before the
        // host checks the session's holder. While the drag is still live,
        // the restored bar (same id) takes it back so the session survives.
        // Hover is not taken back, for the reason ScrollView's
        // `add_scrollbar` gives.
        let axis = orientation.axis();
        if self.scrollbar_drag == Some(axis) {
            self.scrollbar_shared.lock().drag_axis = Some(axis);
        }
        let slot = self.children.len();
        self.children.push(node);
        self.child_bounds.push(Rect::ZERO);
        slot
    }

    /// Unmount the scrollbar child in `slot`, the bar for `axis`. Returns
    /// whether that bar was holding the scrollbars open (hovered or
    /// dragged).
    fn remove_scrollbar_at(
        &mut self,
        slot: usize,
        axis: Axis,
        lifecycle_ctx: &crate::lifecycle::LifecycleContext,
    ) -> bool {
        let mut node = self.children.remove(slot);
        self.child_bounds.remove(slot);
        crate::reconciler::Reconciler::unmount_tree_with_cleanup(
            node.as_mut(),
            lifecycle_ctx.state_storage(),
            lifecycle_ctx.runtime(),
        );
        if let Some(other) = self.v_scrollbar_slot.as_mut()
            && *other > slot
        {
            *other -= 1;
        }
        if let Some(other) = self.h_scrollbar_slot.as_mut()
            && *other > slot
        {
            *other -= 1;
        }
        // A removed bar never gets its `MouseLeft`, so release its hover
        // here; otherwise the next bar for this axis mounts held open. The
        // host ends a drag whose holder is gone, and its `EndDrag` clears
        // `scrollbar_drag` at the next layout, before that layout can mount
        // a bar. Clearing `drag_axis` here only keeps the shared state
        // consistent inside the removal frame, so a surviving bar collapses
        // in that frame; `add_scrollbar` hands the drag back to a bar
        // restored in the same layout.
        self.scrollbar_shared.lock().release_hold(axis)
    }

    /// Park the scrollbar visuals where a fresh build starts them: rest
    /// opacity, rest strip thickness, no track, nothing animating and no
    /// idle fade armed. Only called with no bar mounted, so nothing on screen
    /// changes and the fields settle without marking this grid for another
    /// frame.
    fn rest_scrollbar_visuals(&mut self) {
        self.scrollbar_opacity
            .settle_unnotified(scrollbar_rest_opacity(self.scrollbar_visibility));
        self.scrollbar_strip_thickness
            .settle_unnotified(self.scrollbar_style.thickness);
        self.scrollbar_track_alpha.settle_unnotified(0.0);
        self.scrollbar_idle_handle = None;
        {
            let mut shared = self.scrollbar_shared.lock();
            shared.idle_fade_pending = false;
            shared.idle_fade_deadline = None;
        }
        self.mirror_animated_scrollbar_visuals();
    }

    /// Position scrollbar children at their track strip rects.
    fn layout_scrollbar_children(&mut self, ctx: &mut LayoutCtx) {
        let hot = self.scrollbar_style.thickness_expanded;
        if let Some(slot) = self.v_scrollbar_slot {
            let track = Rect::from_xywh(self.viewport.width - hot, 0.0, hot, self.viewport.height);
            self.child_bounds[slot] = track;
            ctx.layout_child(
                &mut self.children[slot],
                BoxConstraints::tight(track.size),
                true,
            );
        }
        if let Some(slot) = self.h_scrollbar_slot {
            let track = Rect::from_xywh(0.0, self.viewport.height - hot, self.viewport.width, hot);
            self.child_bounds[slot] = track;
            ctx.layout_child(
                &mut self.children[slot],
                BoxConstraints::tight(track.size),
                true,
            );
        }
    }
}

impl Element for VirtualGridElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.advance_layout_authority(constraints, ctx);

        // A BuildContext owns an allocation-backed pending-transaction map.
        // Construct it only when the Cartesian virtualization window actually
        // changed; sub-row motion within one window needs only new bounds.
        let window = self.checked_visible_window();
        if self.realization_suspended {
            return constraints.constrain(self.viewport);
        }
        if let Some(window) = window
            && (self.realized_window != Some(window) || self.pending_content_update.is_some())
        {
            let env = ctx.environment();
            let mut build_ctx = self.layout_build_context(env);
            build_ctx.set_runtime_context(ctx.runtime_context().cloned().or_else(|| {
                self.mount_ctx
                    .as_ref()
                    .map(|mount| mount.runtime_context().clone())
            }));
            if self.pending_content_update.is_some() {
                self.reconcile_content_update(&mut build_ctx);
            } else {
                self.reconcile_visible_window(window, &mut build_ctx);
            }
        }

        // Lay each realized cell out (estimate→measure loop for unknown rows).
        self.layout_cells(ctx);
        // The measure loop can shift the scroll offset; re-derive bounds so the
        // cached child bounds match the offset used at render. A compound
        // parent that owns measurement publication must first adopt the
        // canonical row snapshot and restretch the children; publishing bounds
        // for this superseded natural-measure pass would be both stale and an
        // avoidable exact query per realized row.
        if self.row_measurement_ownership != RowMeasurementOwnership::Parent
            || self.pending_row_measurements.is_empty()
        {
            self.refresh_cell_bounds();
        }

        // Tick scrollbar fades, sync shared state, and reconcile scrollbar children.
        self.tick_scrollbar_fade();
        self.sync_shared_state();
        self.reconcile_scrollbar_children(ctx);
        self.layout_scrollbar_children(ctx);

        constraints.constrain(self.viewport)
    }

    fn sized_by_parent(&self) -> bool {
        // The grid is a relayout boundary: it fills the constraints it is given
        // and its size never depends on its (virtualized) children, so a child
        // change cannot resize it and scroll-driven relayout stays contained.
        true
    }

    fn compute_size(&self, constraints: BoxConstraints) -> Size {
        // Fill the constraints, clamped to a finite size on any unbounded axis
        // (an infinite viewport is meaningless and would poison downstream math).
        let width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            constraints.min.width
        };
        let height = if constraints.has_bounded_height() {
            constraints.max.height
        } else {
            constraints.min.height
        };
        constraints.constrain(Size::new(width, height))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if self.realization_suspended {
            return;
        }
        let bounds = Rect::new(Point::ZERO, size);
        ctx.push_clip(bounds);
        for (slot, _cell) in self.slot_to_cell.iter().enumerate() {
            let Some(node) = self.children.get(slot) else {
                continue;
            };
            let cell_bounds = self.child_bounds[slot];
            ctx.push_transform(Transform2D::from_translation(cell_bounds.origin));
            node.render_culled(ctx, cell_bounds.size);
            ctx.pop_transform();
        }
        ctx.pop_clip();

        // Refresh animated values for paint-only fade frames.
        self.mirror_animated_scrollbar_visuals();

        // Render scrollbar slots (outside the content clip).
        if let Some(slot) = self.v_scrollbar_slot {
            let track = self.child_bounds[slot];
            ctx.push_transform(Transform2D::from_translation(track.origin));
            self.children[slot].render_culled(ctx, track.size);
            ctx.pop_transform();
        }
        if let Some(slot) = self.h_scrollbar_slot {
            let track = self.child_bounds[slot];
            ctx.push_transform(Transform2D::from_translation(track.origin));
            self.children[slot].render_culled(ctx, track.size);
            ctx.pop_transform();
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn participates_in_pointer_signals(&self) -> bool {
        self.scroll_input_enabled && !self.realization_suspended
    }

    fn retains_pointer_session(&self) -> bool {
        !self.realization_suspended
    }

    fn hit_test_transparent(&self) -> bool {
        self.realization_suspended
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    /// `render` clips cells to the viewport (`push_clip(bounds)`), so
    /// hit testing clamps descendant hit regions the same way (audit
    /// C-013). Critical for the overscan band: cells stay realized up
    /// to `DEFAULT_CACHE_MARGIN` px past every edge with
    /// out-of-viewport bounds, and without the clamp those phantom
    /// cells out-z-order whatever visible UI their virtual position
    /// lands on (e.g. a table header above the grid).
    fn clips_content(&self) -> bool {
        true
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

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Accessible for VirtualGridElement {
    fn is_semantic_boundary(&self) -> bool {
        self.realization_suspended
    }

    fn accessibility_child_hidden(&self, _index: usize) -> bool {
        self.realization_suspended
    }
}

impl EventHandler for VirtualGridElement {
    fn on_pointer_signal(&mut self, event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        if !self.scroll_input_enabled || self.realization_suspended {
            return EventOutcome::ignored();
        }
        self.apply_scroll(ScrollInput::from_signal(event), event.timestamp().instant)
    }

    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        if !self.scroll_input_enabled || self.realization_suspended {
            return EventOutcome::ignored();
        }
        self.apply_scroll(ScrollInput::from_gesture(event), event.timestamp().instant)
    }

    fn on_scroll_key(
        &mut self,
        event: &KeyboardEvent,
        timestamp: Instant,
        _bounds: Rect,
    ) -> EventOutcome {
        if !self.scroll_input_enabled || self.realization_suspended {
            return EventOutcome::ignored();
        }
        let KeyboardEvent::Pressed {
            key: Key::Named(key),
            modifiers,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };
        if modifiers.control
            || modifiers.alt
            || modifiers.super_key
            || self.scrollbar_drag.is_some()
        {
            return EventOutcome::ignored();
        }

        let overflow_x = Self::axis_overflows(&self.column_snapshot, self.viewport.width);
        let overflow_y = Self::axis_overflows(&self.row_snapshot, self.viewport.height);
        let mut target = self.viewport_state.position;
        const LINE_STEP: f32 = 40.0;
        let (axis, delta) = match key {
            NamedKey::ArrowUp if overflow_y => (Axis::Vertical, -LINE_STEP),
            NamedKey::ArrowDown if overflow_y => (Axis::Vertical, LINE_STEP),
            NamedKey::ArrowLeft if overflow_x => (Axis::Horizontal, -LINE_STEP),
            NamedKey::ArrowRight if overflow_x => (Axis::Horizontal, LINE_STEP),
            NamedKey::PageUp if overflow_y => (Axis::Vertical, -self.viewport.height),
            NamedKey::PageDown if overflow_y => (Axis::Vertical, self.viewport.height),
            NamedKey::PageUp if overflow_x => (Axis::Horizontal, -self.viewport.width),
            NamedKey::PageDown if overflow_x => (Axis::Horizontal, self.viewport.width),
            NamedKey::Home if overflow_y => {
                target.rows = AxisPosition::START;
                (Axis::Vertical, 0.0)
            }
            NamedKey::End if overflow_y => {
                target.rows = Self::maximum_position(&self.row_snapshot, self.viewport.height)
                    .unwrap_or(target.rows);
                (Axis::Vertical, 0.0)
            }
            NamedKey::Home if overflow_x => {
                target.columns = AxisPosition::START;
                (Axis::Horizontal, 0.0)
            }
            NamedKey::End if overflow_x => {
                target.columns = Self::maximum_position(&self.column_snapshot, self.viewport.width)
                    .unwrap_or(target.columns);
                (Axis::Horizontal, 0.0)
            }
            _ => return EventOutcome::ignored(),
        };
        if delta != 0.0 {
            match axis {
                Axis::Vertical => {
                    target.rows = self
                        .row_snapshot
                        .advance(target.rows, f64::from(delta))
                        .ok()
                        .and_then(|position| {
                            Self::clamp_axis_position(
                                &self.row_snapshot,
                                position,
                                self.viewport.height,
                            )
                            .ok()
                        })
                        .unwrap_or(target.rows);
                }
                Axis::Horizontal => {
                    target.columns = self
                        .column_snapshot
                        .advance(target.columns, f64::from(delta))
                        .ok()
                        .and_then(|position| {
                            Self::clamp_axis_position(
                                &self.column_snapshot,
                                position,
                                self.viewport.width,
                            )
                            .ok()
                        })
                        .unwrap_or(target.columns);
                }
            }
        }

        self.commit_direct_position(target, timestamp)
            .map_or_else(EventOutcome::ignored, |_| {
                EventOutcome::layout().with_layout_target(self.id)
            })
    }

    fn scroll_rect_into_view(
        &mut self,
        target_bounds: Rect,
        viewport_bounds: Rect,
        timestamp: Instant,
    ) -> Option<ScrollReveal> {
        if !self.scroll_input_enabled || self.realization_suspended {
            return None;
        }
        if self.scrollbar_drag.is_some() {
            return None;
        }

        let mut delta_x = 0.0_f32;
        let mut delta_y = 0.0_f32;
        if target_bounds.width() <= viewport_bounds.width() {
            if target_bounds.left() < viewport_bounds.left() {
                delta_x = target_bounds.left() - viewport_bounds.left();
            } else if target_bounds.right() > viewport_bounds.right() {
                delta_x = target_bounds.right() - viewport_bounds.right();
            }
        } else if !(viewport_bounds.left()..viewport_bounds.right()).contains(&target_bounds.left())
        {
            delta_x = target_bounds.left() - viewport_bounds.left();
        }
        if target_bounds.height() <= viewport_bounds.height() {
            if target_bounds.top() < viewport_bounds.top() {
                delta_y = target_bounds.top() - viewport_bounds.top();
            } else if target_bounds.bottom() > viewport_bounds.bottom() {
                delta_y = target_bounds.bottom() - viewport_bounds.bottom();
            }
        } else if !(viewport_bounds.top()..viewport_bounds.bottom()).contains(&target_bounds.top())
        {
            delta_y = target_bounds.top() - viewport_bounds.top();
        }

        let columns = self
            .column_snapshot
            .advance(self.viewport_state.position.columns, f64::from(delta_x))
            .ok()
            .and_then(|position| {
                Self::clamp_axis_position(&self.column_snapshot, position, self.viewport.width).ok()
            })?;
        let rows = self
            .row_snapshot
            .advance(self.viewport_state.position.rows, f64::from(delta_y))
            .ok()
            .and_then(|position| {
                Self::clamp_axis_position(&self.row_snapshot, position, self.viewport.height).ok()
            })?;
        let translation = self.commit_direct_position(GridPosition { rows, columns }, timestamp)?;
        Some(ScrollReveal {
            outcome: EventOutcome::layout().with_layout_target(self.id),
            content_translation: translation,
        })
    }
}

impl Lifecycle for VirtualGridElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let scheduler = Arc::clone(ctx.scheduler());

        // The momentum keep-alive registration is created by the first
        // momentum run (`refresh_momentum_ticker`), not here: registering
        // wakes the host, and a mount alone has no frame to ask for.

        // Attach the momentum state machine so its per-axis controllers can
        // mark this element dirty when they advance the offset.
        if let Some(registry) = ctx.dirty_registry() {
            self.momentum.attach(scheduler, registry.clone(), self.id);
        }

        // Attach scrollbar fade animators.
        self.scrollbar_opacity.attach(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        self.scrollbar_strip_thickness.attach(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        self.scrollbar_track_alpha.attach(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );

        // Retain the mount context so cells built after this point (a scroll or
        // rebuild pulls them in via `update_visible_range`) can be deep-mounted
        // the moment they are built.
        let mut retained = ctx.clone();
        retained.set_current_element_id(None);
        self.mount_ctx = Some(retained);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        // Detach momentum first (cancels in-flight controllers and drops the
        // scheduler / registry handles) then drop the registration.
        self.momentum.detach();
        self.momentum_ticker = None;

        self.scrollbar_idle_handle = None;
        let mut shared = self.scrollbar_shared.lock();
        shared.idle_fade_pending = false;
        shared.idle_fade_deadline = None;
        drop(shared);
        self.scrollbar_opacity.detach();
        self.scrollbar_strip_thickness.detach();
        self.scrollbar_track_alpha.detach();

        self.mount_ctx = None;
        self.pinned_identities.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use crate::component::LayoutModifiers;
    use crate::component::data::LifecycleScope;
    use crate::component::primitives::CircleView;
    use crate::component::primitives::RectView;
    use crate::composites::virtual_grid::AxisExtentProvider;

    fn resolved(spec: AnimationSpec) -> crate::animation::ResolvedAnimationSpec {
        spec.resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
            .expect("normal motion resolves")
    }

    #[derive(Debug)]
    struct SingletonOnlyExtentProvider {
        count: TableIndex,
    }

    impl AxisExtentProvider for SingletonOnlyExtentProvider {
        fn count(&self) -> TableIndex {
            self.count
        }

        fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
            if range.end_exclusive().get() - range.start().get() == 1 {
                Ok(20.0)
            } else {
                Err(AxisGeometryError::CountMismatch)
            }
        }
    }

    #[derive(Debug)]
    struct TinyExtentProvider {
        count: TableIndex,
    }

    impl AxisExtentProvider for TinyExtentProvider {
        fn count(&self) -> TableIndex {
            self.count
        }

        fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
            Ok(range.len() as f64 * 1.0e-20)
        }
    }

    /// Canonical extents `[10^16, 1, 1, ...]` expose why a consumer may not
    /// reconstruct a range by adding rounded partition answers. In particular,
    /// the correctly rounded total of the first two cells is `10^16`, while
    /// adding their individually rounded answers after subtracting a deep
    /// intra-cell anchor produces a different viewport-local coordinate.
    #[derive(Debug)]
    struct CanonicalRangeExtentProvider {
        count: TableIndex,
    }

    impl AxisExtentProvider for CanonicalRangeExtentProvider {
        fn count(&self) -> TableIndex {
            self.count
        }

        fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
            if range.end_exclusive() > self.count {
                return Err(AxisGeometryError::IndexOutOfBounds);
            }
            let unit_cells = range.len() - u64::from(range.contains(TableIndex::ZERO));
            let exact = if range.contains(TableIndex::ZERO) {
                10_000_000_000_000_000_u128 + u128::from(unit_cells)
            } else {
                u128::from(unit_cells)
            };
            Ok(exact as f64)
        }
    }

    fn deterministic_grid<F>(rows: AxisExtents, cols: AxisExtents, builder: F) -> VirtualGrid
    where
        F: Fn(CellVicinity) -> Option<Box<dyn AnyView>> + Send + Sync + 'static,
    {
        VirtualGrid::new(rows, cols, move |cell| {
            builder(cell).map(|view| GridCell::coordinate(cell, view))
        })
        .physics(ScrollPhysics::disabled())
        .scrollbar_visibility(ScrollbarVisibility::Hidden)
    }

    fn test_viewport_pixels(element: &VirtualGridElement) -> ScrollOffset {
        let x = element
            .column_snapshot
            .relative_offset(AxisPosition::START, element.position().columns.leading())
            .unwrap_or(0.0)
            + element.position().columns.intra_cell()
            + f64::from(element.viewport_state().local_displacement.x);
        let y = element
            .row_snapshot
            .relative_offset(AxisPosition::START, element.position().rows.leading())
            .unwrap_or(0.0)
            + element.position().rows.intra_cell()
            + f64::from(element.viewport_state().local_displacement.y);
        ScrollOffset::new(x as f32, y as f32)
    }

    fn test_effective_viewport_pixels(element: &VirtualGridElement) -> ScrollOffset {
        let offset = test_viewport_pixels(element);
        ScrollOffset::new(
            if element.last_layout_bounded_width {
                offset.x
            } else {
                0.0
            },
            if element.last_layout_bounded_height {
                offset.y
            } else {
                0.0
            },
        )
    }

    fn set_test_viewport_pixels(element: &mut VirtualGridElement, offset: ScrollOffset) {
        let rows = if offset.y >= 0.0 {
            element
                .row_snapshot
                .advance(AxisPosition::START, f64::from(offset.y))
                .unwrap_or(AxisPosition::START)
        } else {
            AxisPosition::START
        };
        let columns = if offset.x >= 0.0 {
            element
                .column_snapshot
                .advance(AxisPosition::START, f64::from(offset.x))
                .unwrap_or(AxisPosition::START)
        } else {
            AxisPosition::START
        };
        element
            .set_synchronized_viewport_state(GridViewportState {
                position: GridPosition { rows, columns },
                local_displacement: Point::new(offset.x.min(0.0), offset.y.min(0.0)),
            })
            .expect("test viewport state is valid");
    }

    fn test_visible_range(
        axis: &AxisExtents,
        offset: f32,
        viewport_extent: f32,
        cache_margin: f32,
    ) -> AxisRange {
        let snapshot = axis.snapshot();
        let position = snapshot
            .advance(AxisPosition::START, f64::from(offset.max(0.0)))
            .expect("test offset is valid");
        crate::composites::virtual_grid::calculate_axis_window(
            &snapshot,
            AxisWindowRequest {
                position,
                viewport_extent: f64::from(viewport_extent),
                overscan_before: f64::from(cache_margin),
                overscan_after: f64::from(cache_margin),
                predicted_before: 0.0,
                predicted_after: 0.0,
            },
        )
        .expect("test window is valid")
        .overscan
    }

    fn scroll_test_grid(physics: ScrollPhysics, rows: usize) -> VirtualGridElement {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(rows).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        )
        .physics(physics);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );
        element
    }

    fn attach_grid_momentum(
        element: &mut VirtualGridElement,
        start: Instant,
    ) -> Arc<crate::scheduler::SchedulerBinding> {
        let clock = Arc::new(crate::animation::FakeAnimationClock::new(start))
            as Arc<dyn crate::animation::AnimationClock>;
        let tx = crate::app::wake::WakeSlot::new();
        let binding = crate::scheduler::SchedulerBinding::new(clock, tx);
        let registry = Arc::new(crate::reactive::DirtyRegistry::new());
        element
            .momentum
            .attach(Arc::clone(&binding), registry, element.id);
        binding
    }

    fn pump_grid_momentum(binding: &Arc<crate::scheduler::SchedulerBinding>, now: Instant) {
        binding.fire_at(now);
    }

    fn apply_trackpad(
        element: &mut VirtualGridElement,
        dy: f32,
        phase: crate::input::TouchPhase,
        now: Instant,
    ) -> EventOutcome {
        element.apply_scroll(
            ScrollInput {
                dx: 0.0,
                dy,
                phase,
                source: crate::input::ScrollSource::Trackpad,
                scale: 0.0,
            },
            now,
        )
    }

    fn apply_line_wheel(
        element: &mut VirtualGridElement,
        lines_y: f32,
        now: Instant,
    ) -> EventOutcome {
        let event = PointerSignalEvent::Scroll {
            delta: crate::input::ScrollDelta::Lines { x: 0.0, y: lines_y },
            x: 25.0,
            y: 30.0,
            timestamp: crate::component::EventTimestamp {
                instant: now,
                received: now,
                tick: 0,
            },
        };
        EventHandler::on_pointer_signal(element, &event, Rect::from_xywh(0.0, 0.0, 50.0, 60.0))
    }

    fn assert_scroll_physics_eq(actual: ScrollPhysics, expected: ScrollPhysics) {
        assert_eq!(actual.enabled, expected.enabled);
        assert_eq!(actual.friction, expected.friction);
        assert_eq!(actual.min_fling_velocity, expected.min_fling_velocity);
        assert_eq!(actual.max_velocity, expected.max_velocity);
        assert_eq!(actual.velocity_window, expected.velocity_window);
        assert_eq!(actual.settling_epsilon, expected.settling_epsilon);
        assert_eq!(actual.os_inertia_window, expected.os_inertia_window);
        assert_eq!(actual.smooth_wheel, expected.smooth_wheel);
        assert_eq!(actual.wheel_smooth_duration, expected.wheel_smooth_duration);
        assert_eq!(actual.rubber_band, expected.rubber_band);
        assert_eq!(actual.max_overscroll, expected.max_overscroll);
        assert_eq!(actual.spring_back_response, expected.spring_back_response);
        assert_eq!(actual.spring_back_damping, expected.spring_back_damping);
    }

    #[test]
    fn virtual_grid_defaults_to_modern_scroll_policy() {
        let grid = VirtualGrid::new(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        );

        assert_scroll_physics_eq(grid.physics, ScrollPhysics::default());
        assert!(matches!(
            grid.scrollbar_visibility,
            ScrollbarVisibility::Auto
        ));
    }

    #[test]
    fn prepared_axis_projections_reuse_the_exact_stamped_grid_window() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(1_000_000), 20.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(1_000_000), 50.0).unwrap(),
            |_cell| None,
        )
        .cache_margin(75.0)
        .initial_position(GridPosition {
            rows: AxisPosition::new(TableIndex::new(800_000), 3.0).unwrap(),
            columns: AxisPosition::new(TableIndex::new(900_000), 7.0).unwrap(),
        });
        let element = View::build(&view, &mut build_ctx);
        let prepared = element
            .prepare_viewport(Size::new(410.0, 230.0), Instant::now())
            .unwrap();

        let rows = prepared.row_axis();
        let columns = prepared.column_axis();
        assert!(rows.metrics.same_state(&prepared.rows));
        assert!(columns.metrics.same_state(&prepared.columns));
        assert_eq!(rows.position, prepared.position.rows);
        assert_eq!(columns.position, prepared.position.columns);
        assert_eq!(rows.viewport_extent, 230.0);
        assert_eq!(columns.viewport_extent, 410.0);
        assert_eq!(rows.window.visible, prepared.window.visible.rows);
        assert_eq!(rows.window.overscan, prepared.window.overscan.rows);
        assert_eq!(rows.window.predicted, prepared.window.predicted.rows);
        assert_eq!(columns.window.visible, prepared.window.visible.columns);
        assert_eq!(columns.window.overscan, prepared.window.overscan.columns);
        assert_eq!(columns.window.predicted, prepared.window.predicted.columns);
    }

    #[test]
    fn set_axis_snapshots_is_atomic_when_bounded_clamping_rejects_provider_geometry() {
        let mut element = scroll_test_grid(ScrollPhysics::disabled(), 20);
        element
            .set_position(GridPosition {
                rows: AxisPosition::new(TableIndex::new(5), 3.0).unwrap(),
                columns: AxisPosition::START,
            })
            .unwrap();
        let prepared = element
            .prepare_viewport(element.viewport, Instant::now())
            .unwrap();
        element.set_prepared_viewport(prepared).unwrap();

        let rows_before = element.row_snapshot.clone();
        let columns_before = element.column_snapshot.clone();
        let viewport_before = element.viewport_state();
        let prepared_before = element.prepared_viewport.clone().unwrap();
        let realized_before = element.realized_window;
        let bounds_before = element.child_bounds.clone();

        let replacement_rows = AxisExtents::uniform(TableIndex::new(25), 15.0)
            .unwrap()
            .snapshot();
        let malformed_columns =
            AxisExtents::provider_backed(Arc::new(SingletonOnlyExtentProvider {
                count: TableIndex::new(2),
            }))
            .unwrap()
            .snapshot();

        assert_eq!(
            element.set_axis_snapshots(replacement_rows, malformed_columns),
            Err(AxisGeometryError::CountMismatch),
        );
        assert!(element.row_snapshot.same_state(&rows_before));
        assert!(element.column_snapshot.same_state(&columns_before));
        assert_eq!(element.viewport_state(), viewport_before);
        assert_eq!(element.realized_window, realized_before);
        assert_eq!(element.child_bounds, bounds_before);

        let prepared_after = element.prepared_viewport.as_ref().unwrap();
        assert!(prepared_after.rows.same_state(&prepared_before.rows));
        assert!(prepared_after.columns.same_state(&prepared_before.columns));
        assert_eq!(prepared_after.position, prepared_before.position);
        assert_eq!(prepared_after.viewport, prepared_before.viewport);
        assert_eq!(prepared_after.window, prepared_before.window);
    }

    #[test]
    fn candidate_snapshot_preparation_is_non_mutating_when_window_geometry_fails() {
        let mut element = scroll_test_grid(ScrollPhysics::disabled(), 20);
        element
            .set_position(GridPosition {
                rows: AxisPosition::new(TableIndex::new(5), 3.0).unwrap(),
                columns: AxisPosition::START,
            })
            .unwrap();
        let prepared = element
            .prepare_viewport(element.viewport, Instant::now())
            .unwrap();
        element.set_prepared_viewport(prepared).unwrap();

        let rows_before = element.row_snapshot.clone();
        let columns_before = element.column_snapshot.clone();
        let viewport_before = element.viewport_state();
        let prepared_before = element.prepared_viewport.clone().unwrap();

        let replacement_rows = AxisExtents::uniform(TableIndex::new(25), 15.0)
            .unwrap()
            .snapshot();
        let malformed_columns =
            AxisExtents::provider_backed(Arc::new(SingletonOnlyExtentProvider {
                count: TableIndex::new(2),
            }))
            .unwrap()
            .snapshot();

        assert!(matches!(
            element.prepare_viewport_for_axis_snapshots(
                replacement_rows,
                malformed_columns,
                element.viewport,
                Instant::now(),
            ),
            Err(AxisGeometryError::CountMismatch)
        ));
        assert!(element.row_snapshot.same_state(&rows_before));
        assert!(element.column_snapshot.same_state(&columns_before));
        assert_eq!(element.viewport_state(), viewport_before);
        let prepared_after = element.prepared_viewport.as_ref().unwrap();
        assert!(prepared_after.rows.same_state(&prepared_before.rows));
        assert!(prepared_after.columns.same_state(&prepared_before.columns));
        assert_eq!(prepared_after.position, prepared_before.position);
        assert_eq!(prepared_after.viewport, prepared_before.viewport);
        assert_eq!(prepared_after.window, prepared_before.window);
    }

    #[test]
    fn fresh_content_lineage_replacement_preserves_only_validated_configuration_and_anchor() {
        let mut element = scroll_test_grid(ScrollPhysics::disabled(), 20);
        element
            .set_position(GridPosition {
                rows: AxisPosition::new(TableIndex::new(5), 3.0).unwrap(),
                columns: AxisPosition::START,
            })
            .unwrap();
        let prepared = element
            .prepare_viewport(element.viewport, Instant::now())
            .unwrap();
        element.set_prepared_viewport(prepared).unwrap();
        element
            .apply_content_update(GridContentUpdate::new(1, GridChangeSet::reset()))
            .unwrap();

        let old_id = element.id;
        let rows_before = element.row_snapshot.clone();
        let columns_before = element.column_snapshot.clone();
        let viewport_before = element.viewport;
        let position_before = element.position();
        let replacement = element.fresh_content_lineage_replacement().unwrap();

        assert_ne!(replacement.id, old_id);
        assert!(replacement.row_snapshot.same_state(&rows_before));
        assert!(replacement.column_snapshot.same_state(&columns_before));
        assert_eq!(replacement.viewport, viewport_before);
        assert_eq!(replacement.position(), position_before);
        assert_eq!(replacement.content_update.revision, 0);
        assert!(replacement.pending_content_update.is_none());
        assert!(replacement.children.is_empty());
        assert!(replacement.pinned_identities.is_empty());
        assert!(replacement.pending_row_measurements.is_empty());
        assert!(replacement.pending_column_intrinsic_measurements.is_empty());
        assert!(replacement.prepared_viewport.is_none());
        assert!(replacement.mount_ctx.is_none());
        assert!(replacement.momentum_ticker.is_none());
    }

    #[test]
    fn pinning_a_realized_coordinate_reuses_identity_without_rebuilding() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let builder_calls = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&builder_calls);
        let view = VirtualGrid::new(
            AxisExtents::uniform(TableIndex::new(1), 20.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(1), 20.0).unwrap(),
            move |cell| {
                calls.fetch_add(1, Ordering::Relaxed);
                Some(GridCell::new(
                    GridCellIdentity::new(cell),
                    Box::new(RectView::new()),
                ))
            },
        )
        .cache_margin(0.0)
        .physics(ScrollPhysics::disabled())
        .scrollbar_visibility(ScrollbarVisibility::Hidden);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(20.0, 20.0)),
            &mut layout_ctx,
        );

        let cell = CellVicinity::new(TableIndex::ZERO, TableIndex::ZERO);
        builder_calls.store(0, Ordering::Relaxed);
        let identity = element.pin_cell(cell).unwrap();
        assert_eq!(
            builder_calls.load(Ordering::Relaxed),
            0,
            "pinning an already-realized coordinate must reuse its reconciled identity",
        );
        element.unpin_identity(&identity);

        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        let repinned = element.pin_cell(cell).unwrap();
        let allocations = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);
        assert_eq!(repinned, identity);
        assert_eq!(builder_calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            allocations.allocs, 0,
            "a warm realized-coordinate pin must not allocate on the current thread",
        );
    }

    #[test]
    fn repinning_a_coordinate_replaces_a_stale_retained_identity() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let identity_revision = Arc::new(AtomicUsize::new(0));
        let revision = Arc::clone(&identity_revision);
        let view = VirtualGrid::new(
            AxisExtents::uniform(TableIndex::new(1), 20.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(1), 20.0).unwrap(),
            move |cell| {
                Some(GridCell::new(
                    GridCellIdentity::new((cell, revision.load(Ordering::Relaxed))),
                    Box::new(RectView::new()),
                ))
            },
        )
        .cache_margin(0.0)
        .physics(ScrollPhysics::disabled())
        .scrollbar_visibility(ScrollbarVisibility::Hidden);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(20.0, 20.0)),
            &mut layout_ctx,
        );

        let cell = CellVicinity::new(TableIndex::ZERO, TableIndex::ZERO);
        let original = element.pin_cell(cell).unwrap();
        assert!(element.pinned_identities.contains(&original));

        identity_revision.store(1, Ordering::Relaxed);
        element
            .apply_content_update(GridContentUpdate::new(1, GridChangeSet::reset()))
            .unwrap();
        let replacement = element.pin_cell(cell).unwrap();

        assert_ne!(replacement, original);
        assert!(!element.pinned_identities.contains(&original));
        assert!(element.pinned_identities.contains(&replacement));
        assert_eq!(element.pinned_count(), 1);
    }

    #[test]
    fn content_damage_reconciles_changed_pinned_slot_outside_overscan() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let target = CellVicinity::new(TableIndex::ZERO, TableIndex::ZERO);
        let target_builds = Arc::new(AtomicUsize::new(0));
        let builds = Arc::clone(&target_builds);
        let view = VirtualGrid::new(
            AxisExtents::uniform(TableIndex::new(4), 20.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(1), 20.0).unwrap(),
            move |cell| {
                if cell == target {
                    builds.fetch_add(1, Ordering::Relaxed);
                }
                Some(GridCell::new(
                    GridCellIdentity::new(cell),
                    Box::new(RectView::new()),
                ))
            },
        )
        .cache_margin(0.0)
        .physics(ScrollPhysics::disabled())
        .scrollbar_visibility(ScrollbarVisibility::Hidden);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let constraints = BoxConstraints::tight(Size::new(20.0, 20.0));
        Element::layout(&mut element, constraints, &mut layout_ctx);

        let identity = element.pin_cell(target).unwrap();
        element
            .set_position(GridPosition {
                rows: AxisPosition::new(TableIndex::new(2), 0.0).unwrap(),
                columns: AxisPosition::START,
            })
            .unwrap();
        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert!(element.pinned_identities.contains(&identity));
        assert!(element.cell_to_slot.contains_key(&target));
        target_builds.store(0, Ordering::Relaxed);

        element
            .apply_content_update(GridContentUpdate::new(
                1,
                GridChangeSet::from_range(CellRange::new(
                    AxisRange::new(TableIndex::ZERO, TableIndex::new(1)).unwrap(),
                    AxisRange::new(TableIndex::ZERO, TableIndex::new(1)).unwrap(),
                )),
            ))
            .unwrap();
        Element::layout(&mut element, constraints, &mut layout_ctx);

        assert_eq!(
            target_builds.load(Ordering::Relaxed),
            1,
            "changed pinned slots must reconcile without scanning logical cells",
        );
        assert!(element.pinned_identities.contains(&identity));
        assert!(element.cell_to_slot.contains_key(&target));
    }

    #[test]
    fn offscreen_identity_pin_follows_swap_without_retaining_new_coordinate_occupant() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let swapped = Arc::new(AtomicBool::new(false));
        let builder_swapped = Arc::clone(&swapped);
        let view = VirtualGrid::new(
            AxisExtents::uniform(TableIndex::new(3), 20.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(1), 20.0).unwrap(),
            move |cell| {
                let is_swapped = builder_swapped.load(Ordering::Relaxed);
                let key = match (cell.row.get(), is_swapped) {
                    (0, false) | (2, true) => "A",
                    (2, false) | (0, true) => "B",
                    _ => "C",
                };
                Some(GridCell::new(
                    GridCellIdentity::new(key),
                    Box::new(RectView::new()),
                ))
            },
        )
        .cache_margin(0.0)
        .physics(ScrollPhysics::disabled())
        .scrollbar_visibility(ScrollbarVisibility::Hidden);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let constraints = BoxConstraints::tight(Size::new(20.0, 20.0));
        Element::layout(&mut element, constraints, &mut layout_ctx);

        let pinned_a = element
            .pin_cell(CellVicinity::new(TableIndex::ZERO, TableIndex::ZERO))
            .unwrap();
        assert_eq!(pinned_a, GridCellIdentity::new("A"));
        element
            .set_position(GridPosition {
                rows: AxisPosition::new(TableIndex::new(2), 0.0).unwrap(),
                columns: AxisPosition::START,
            })
            .unwrap();
        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert_eq!(element.slot_to_cell.len(), 2);

        swapped.store(true, Ordering::Relaxed);
        element
            .apply_content_update(GridContentUpdate::new(1, GridChangeSet::reset()))
            .unwrap();
        Element::layout(&mut element, constraints, &mut layout_ctx);

        assert!(element.pinned_identities.contains(&pinned_a));
        let a_slot = element.identity_to_slot[&pinned_a];
        assert_eq!(element.slot_to_cell[a_slot].row, TableIndex::new(2));
        assert!(
            !element
                .identity_to_slot
                .contains_key(&GridCellIdentity::new("B")),
            "the unpinned new occupant of A's old coordinate must not remain offscreen",
        );
        assert_eq!(element.slot_to_cell.len(), 1);
    }

    #[test]
    fn parent_owned_rows_report_sorted_maxima_without_publishing_or_correcting() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let rows = AxisExtents::estimated(TableIndex::new(2), 30.0).unwrap();
        let view = deterministic_grid(
            rows.clone(),
            AxisExtents::uniform(TableIndex::new(10), 50.0).unwrap(),
            |cell| {
                let height = match (cell.row.get(), cell.col.get()) {
                    (0, 0) => 20.0,
                    (0, _) => 80.0,
                    (1, 0) => 55.0,
                    _ => 40.0,
                };
                Some(Box::new(RectView::new().frame_height(height)) as Box<dyn AnyView>)
            },
        )
        .row_measurement_ownership(RowMeasurementOwnership::Parent);
        let mut element = View::build(&view, &mut build_ctx);
        element
            .set_synchronized_viewport_state(GridViewportState {
                position: GridPosition {
                    rows: AxisPosition::START,
                    columns: AxisPosition::new(TableIndex::new(1), 0.0).unwrap(),
                },
                local_displacement: Point::new(-7.0, -9.0),
            })
            .unwrap();
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(150.0, 100.0)),
            &mut layout_ctx,
        );

        assert_eq!(rows.snapshot().version(), 0, "the child must not publish");
        assert_eq!(element.row_snapshot.version(), 0);
        let measurements = element.take_row_measurements();
        assert_eq!(
            measurements,
            vec![
                AxisMeasurement {
                    index: TableIndex::ZERO,
                    extent: 80.0
                },
                AxisMeasurement {
                    index: TableIndex::new(1),
                    extent: 55.0
                },
            ],
        );

        let columns_before = element.position().columns;
        let displacement_before = element.viewport_state().local_displacement;
        let pending = rows
            .snapshot()
            .applying_measurements(element.position().rows, &measurements)
            .unwrap();
        assert_eq!(
            element.accept_parent_row_snapshot(pending.extents.clone(), pending.corrected_anchor,),
            Err(AxisGeometryError::StaleSnapshot),
            "an unpublished derived snapshot is not parent authority",
        );
        rows.publish(pending.extents.clone()).unwrap();
        element
            .accept_parent_row_snapshot(pending.extents, pending.corrected_anchor)
            .unwrap();
        assert_eq!(element.position().columns, columns_before);
        assert_eq!(
            element.viewport_state().local_displacement,
            displacement_before,
        );
        assert!(element.take_row_measurements().is_empty());

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(150.0, 100.0)),
            &mut layout_ctx,
        );
        assert!(
            element.take_row_measurements().is_empty(),
            "the same-frame restretch must not duplicate acknowledged reports",
        );
        assert_eq!(
            element.row_snapshot.extent_at(TableIndex::ZERO).unwrap(),
            80.0
        );
    }

    #[test]
    fn replacing_column_owner_preserves_rows_and_adopts_the_new_lineage() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let rows = AxisExtents::uniform(TableIndex::new(10), 30.0).unwrap();
        let columns = AxisExtents::uniform(TableIndex::new(10), 80.0).unwrap();
        let view = deterministic_grid(rows, columns, |_| None);
        let mut element = View::build(&view, &mut build_ctx);
        element
            .set_position(GridPosition {
                rows: AxisPosition::new(TableIndex::new(4), 0.0).unwrap(),
                columns: AxisPosition::new(TableIndex::new(7), 0.0).unwrap(),
            })
            .unwrap();
        let row_before = element.position().rows;
        let old_lineage = element.column_snapshot.lineage();

        let replacement = AxisExtents::estimated(TableIndex::new(3), 120.0).unwrap();
        element.set_column_extents(replacement.clone()).unwrap();

        assert_eq!(element.position().rows, row_before);
        assert_eq!(element.position().columns.leading(), TableIndex::new(3));
        assert_eq!(
            element.column_snapshot.lineage(),
            replacement.snapshot().lineage()
        );
        assert_ne!(element.column_snapshot.lineage(), old_lineage);
        assert!(element.prepared_viewport.is_none());
    }

    #[test]
    fn disabled_scroll_owner_ignores_every_motion_path_and_survives_replacement() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = VirtualGrid::new(
            AxisExtents::uniform(TableIndex::new(100), 20.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(100), 40.0).unwrap(),
            |_cell| None,
        )
        .scroll_input_enabled(false)
        .scrollbar_visibility(ScrollbarVisibility::Hidden);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let runtime_context = RuntimeContext::new(runtime.handle().clone());
        let mut mount =
            MountContext::with_runtime_context(runtime_context, Arc::clone(&harness.scheduler))
                .with_dirty_registry(Arc::clone(&harness.registry));
        Lifecycle::on_mount(&mut element, &mut mount);
        element.set_scroll_input_enabled(true);
        element.momentum.animate_y_to(
            200.0,
            0.0,
            resolved(AnimationSpec::linear(std::time::Duration::from_millis(200))),
        );
        element.refresh_momentum_ticker();
        assert!(element.momentum.is_active());
        assert!(
            element
                .momentum_ticker
                .as_ref()
                .is_some_and(FrameRegistration::is_active)
        );
        element.set_scroll_input_enabled(false);
        assert!(!element.momentum.is_active());
        assert!(
            !element
                .momentum_ticker
                .as_ref()
                .is_some_and(FrameRegistration::is_active)
        );
        let before = element.position();
        let now = Instant::now();
        assert!(apply_line_wheel(&mut element, 3.0, now).is_ignored());
        let gesture = PointerGestureEvent::PanZoomUpdate {
            pan_delta: (30.0, 40.0),
            scale_delta: 0.0,
            x: 10.0,
            y: 10.0,
            timestamp: crate::component::EventTimestamp {
                instant: now,
                received: now,
                tick: 1,
            },
        };
        assert!(
            EventHandler::on_pointer_gesture(
                &mut element,
                &gesture,
                Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
            )
            .is_ignored()
        );
        let key = KeyboardEvent::Pressed {
            key: crate::input::Key::Named(crate::input::NamedKey::PageDown),
            physical_key: crate::input::PhysicalKey::Unidentified,
            modifiers: crate::input::Modifiers::default(),
            repeat: false,
            text: None,
        };
        assert!(
            EventHandler::on_scroll_key(
                &mut element,
                &key,
                now,
                Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
            )
            .is_ignored()
        );
        assert!(
            EventHandler::scroll_rect_into_view(
                &mut element,
                Rect::from_xywh(0.0, 500.0, 40.0, 20.0),
                Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
                now,
            )
            .is_none()
        );
        assert_eq!(element.position(), before);
        assert!(!element.participates_in_pointer_signals());

        let replacement = element.fresh_content_lineage_replacement().unwrap();
        assert!(!replacement.scroll_input_enabled());
        assert!(!replacement.participates_in_pointer_signals());

        let enabled = view.clone().scroll_input_enabled(true);
        enabled.rebuild(&mut element, &mut build_ctx);
        assert!(element.scroll_input_enabled());
        view.rebuild(&mut element, &mut build_ctx);
        assert!(!element.scroll_input_enabled());
    }

    #[test]
    fn explicit_candidate_prepare_clamps_only_when_the_viewport_requires_it() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(10), 20.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(10), 100.0).unwrap(),
            |_| None,
        );
        let mut element = View::build(&view, &mut build_ctx);
        let requested = GridPosition {
            rows: AxisPosition::START,
            columns: AxisPosition::new(TableIndex::new(9), 0.0).unwrap(),
        };
        element.set_position(requested).unwrap();
        let rows = element.row_snapshot.clone();
        let columns = element.column_snapshot.clone();

        let large = element
            .prepare_viewport_for_axis_snapshots_at(
                rows.clone(),
                columns.clone(),
                requested,
                Size::new(400.0, 100.0),
                Instant::now(),
            )
            .unwrap();
        assert_eq!(large.position.columns.leading(), TableIndex::new(6));
        element.set_position(large.position).unwrap();
        element.set_prepared_viewport(large.clone()).unwrap();

        let smaller = element
            .prepare_viewport_for_axis_snapshots_at(
                rows,
                columns,
                large.position,
                Size::new(100.0, 100.0),
                Instant::now(),
            )
            .unwrap();
        assert_eq!(smaller.position, large.position);
    }

    #[test]
    fn intrinsic_column_flags_follow_reconcile_moves_and_both_recycler_paths() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let swapped = Arc::new(AtomicBool::new(false));
        let swapped_for_builder = Arc::clone(&swapped);
        let view = VirtualGrid::new(
            AxisExtents::uniform(TableIndex::new(1), 40.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(2), 100.0).unwrap(),
            move |cell| {
                let a =
                    (cell.col == TableIndex::ZERO) != swapped_for_builder.load(Ordering::Relaxed);
                let identity = GridCellIdentity::new(if a { "A" } else { "B" });
                let cell = GridCell::new(
                    identity,
                    Box::new(CircleView::new().radius(if a { 20.0 } else { 50.0 })),
                );
                Some(if a {
                    cell.with_column_intrinsic_measurement()
                } else {
                    cell
                })
            },
        )
        .cache_margin(0.0)
        .physics(ScrollPhysics::disabled())
        .scrollbar_visibility(ScrollbarVisibility::Hidden);
        let mut element = View::build(&view, &mut build_ctx);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let runtime_ctx = RuntimeContext::new(runtime.handle().clone());
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            Instant::now(),
            None,
            Some(&runtime_ctx),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
        );

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(200.0, 40.0)),
            &mut layout_ctx,
        );
        assert_eq!(
            element.take_column_intrinsic_measurements(),
            vec![AxisMeasurement {
                index: TableIndex::ZERO,
                extent: 40.0
            }],
        );
        let pinned_a = element
            .pin_cell(CellVicinity::new(TableIndex::ZERO, TableIndex::ZERO))
            .unwrap();
        assert_eq!(pinned_a, GridCellIdentity::new("A"));

        swapped.store(true, Ordering::Relaxed);
        element
            .apply_content_update(GridContentUpdate::new(1, GridChangeSet::reset()))
            .unwrap();
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(200.0, 40.0)),
            &mut layout_ctx,
        );
        assert_eq!(
            element.take_column_intrinsic_measurements(),
            vec![AxisMeasurement {
                index: TableIndex::new(1),
                extent: 40.0
            }],
            "the opt-in must move with stable identity during content reconcile",
        );
        assert!(element.pinned_identities.contains(&pinned_a));
        assert!(
            !element
                .pinned_identities
                .contains(&GridCellIdentity::new("B")),
            "identity pins must not transfer to a coordinate's new occupant",
        );
        let a_slot = element.identity_to_slot[&pinned_a];
        assert_eq!(element.slot_to_cell[a_slot].col, TableIndex::new(1));
        element.unpin_identity(&pinned_a);

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 40.0)),
            &mut layout_ctx,
        );
        assert!(element.take_column_intrinsic_measurements().is_empty());
        element
            .set_position(GridPosition {
                rows: AxisPosition::START,
                columns: AxisPosition::new(TableIndex::new(1), 0.0).unwrap(),
            })
            .unwrap();
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 40.0)),
            &mut layout_ctx,
        );
        assert_eq!(
            element.take_column_intrinsic_measurements(),
            vec![AxisMeasurement {
                index: TableIndex::new(1),
                extent: 40.0
            }],
            "the flag must remain parallel after ordinary window recycling",
        );
    }

    #[test]
    fn smooth_line_wheel_schedules_a_clamped_target_without_a_direct_step() {
        let physics = ScrollPhysics {
            smooth_wheel: true,
            ..ScrollPhysics::default()
        };
        // 5 * 20 px of content in a 60 px viewport => max scroll = 40 px.
        let mut element = scroll_test_grid(physics, 5);
        let now = Instant::now();

        let outcome = apply_line_wheel(&mut element, -3.0, now);

        assert!(outcome.is_handled());
        assert_eq!(
            test_viewport_pixels(&element).y,
            0.0,
            "the tween owns the future offset"
        );
        assert_eq!(element.momentum.tween_target_y(), Some(40.0));
    }

    #[test]
    fn completed_grid_tween_drains_its_terminal_offset_sample() {
        let mut element = scroll_test_grid(ScrollPhysics::default(), 5);
        let start = Instant::now();
        let binding = attach_grid_momentum(&mut element, start);
        element.momentum.animate_y_to(
            40.0,
            0.0,
            resolved(AnimationSpec::ease_out(std::time::Duration::from_millis(
                100,
            ))),
        );

        pump_grid_momentum(&binding, start);
        let settled = start + std::time::Duration::from_secs(1);
        pump_grid_momentum(&binding, settled);
        assert!(!element.momentum.is_active(), "precondition: tween settled");
        assert_eq!(
            test_viewport_pixels(&element).y,
            0.0,
            "layout has not drained the sample yet"
        );

        element.consume_momentum_updates(settled);

        assert_eq!(
            test_viewport_pixels(&element).y,
            40.0,
            "the terminal controller write must survive the active-to-idle edge",
        );
    }

    #[test]
    fn ballistic_grid_motion_keeps_auto_scrollbar_idle_deadline_fresh() {
        let mut element = scroll_test_grid(ScrollPhysics::default(), 100);
        element.scrollbar_visibility = ScrollbarVisibility::Auto;
        let start = Instant::now();
        element.last_frame_time = start;
        element.note_scroll_change();
        let initial_deadline = element
            .scrollbar_shared
            .lock()
            .idle_fade_deadline
            .expect("initial scroll activity arms fade");

        let binding = attach_grid_momentum(&mut element, start);
        element.momentum.animate_y_to(
            100.0,
            0.0,
            resolved(AnimationSpec::ease_out(std::time::Duration::from_secs(1))),
        );
        pump_grid_momentum(&binding, start);
        let mid = start + std::time::Duration::from_millis(500);
        pump_grid_momentum(&binding, mid);
        element.last_frame_time = mid;

        element.consume_momentum_updates(mid);

        let refreshed_deadline = element
            .scrollbar_shared
            .lock()
            .idle_fade_deadline
            .expect("ballistic movement keeps fade armed");
        assert!(
            test_viewport_pixels(&element).y > 0.0,
            "precondition: controller advanced"
        );
        assert!(
            refreshed_deadline > initial_deadline,
            "the scrollbar must not begin fading while content is still moving",
        );
        assert_eq!(refreshed_deadline, mid + SCROLLBAR_IDLE_DELAY);
    }

    /// A grid with an `Auto` scrollbar whose three animated fields run on a
    /// fake-clock binding and mark a caller-visible registry; the binding's
    /// clock starts at the returned instant.
    fn auto_grid_with_scrollbar_animators() -> (
        VirtualGridElement,
        Arc<crate::scheduler::SchedulerBinding>,
        Arc<DirtyRegistry>,
        Instant,
    ) {
        let mut element = scroll_test_grid(ScrollPhysics::default(), 100);
        element.scrollbar_visibility = ScrollbarVisibility::Auto;
        let start = Instant::now();
        element.last_frame_time = start;
        let clock = Arc::new(crate::animation::FakeAnimationClock::new(start))
            as Arc<dyn crate::animation::AnimationClock>;
        let binding =
            crate::scheduler::SchedulerBinding::new(clock, crate::app::wake::WakeSlot::new());
        let registry = Arc::new(DirtyRegistry::new());
        let id = element.id;
        for field in [
            &mut element.scrollbar_opacity,
            &mut element.scrollbar_strip_thickness,
            &mut element.scrollbar_track_alpha,
        ] {
            field.attach_explicit(
                &binding,
                Some((Arc::clone(&registry), id)),
                Lane::Paint,
                Activity::Essential,
            );
        }
        (element, binding, registry, start)
    }

    /// Hover shows at once on a grid's scrollbar, as on a scroll view's: the
    /// layout that finds the pointer on the bar makes it opaque, wide and
    /// lit, with no animation frames. Leaving the bar still eases back.
    #[test]
    fn hover_snaps_the_grid_scrollbar_in_the_hovering_layout_and_eases_out() {
        let (mut element, binding, registry, start) = auto_grid_with_scrollbar_animators();
        let style = element.scrollbar_style.clone();
        assert!(
            element.scrollbar_opacity.value().abs() < f32::EPSILON,
            "precondition: an Auto bar at rest is transparent"
        );

        element.scrollbar_shared.lock().hover_axis = Some(Axis::Vertical);
        element.tick_scrollbar_fade();

        assert!((element.scrollbar_opacity.value() - 1.0).abs() < f32::EPSILON);
        assert!(
            (element.scrollbar_strip_thickness.value() - style.thickness_expanded).abs()
                < f32::EPSILON
        );
        assert!((element.scrollbar_track_alpha.value() - 1.0).abs() < f32::EPSILON);
        assert_eq!(
            binding.registration_stats().firing(),
            0,
            "a hover that shows at once runs no animation frames"
        );

        element.scrollbar_shared.lock().hover_axis = None;
        element.tick_scrollbar_fade();
        assert!(
            binding.registration_stats().firing() > 0,
            "leaving the bar eases the strip and the track back"
        );
        binding.fire_at(start);
        binding.fire_at(start + SCROLLBAR_EXPAND_OUT / 2);
        let strip = element.scrollbar_strip_thickness.value();
        assert!(
            strip > style.thickness && strip < style.thickness_expanded,
            "mid collapse: {strip}"
        );

        // Once the way back has run to its end, a new hover snaps the bar
        // again without marking the grid: the layout that snaps it paints it
        // in that frame, and a mark would only draw that frame again next.
        binding.fire_at(start + SCROLLBAR_EXPAND_OUT * 2);
        assert_eq!(
            binding.registration_stats().firing(),
            0,
            "precondition: the way back ran to its end"
        );
        registry.clear();
        element.scrollbar_shared.lock().hover_axis = Some(Axis::Vertical);
        element.tick_scrollbar_fade();
        assert!(
            (element.scrollbar_strip_thickness.value() - style.thickness_expanded).abs()
                < f32::EPSILON
        );
        assert!((element.scrollbar_track_alpha.value() - 1.0).abs() < f32::EPSILON);
        assert!(
            !registry.has_dirty(),
            "the snap marks nothing for a next frame (paint-only: {:?})",
            registry.drain_paint_only()
        );
    }

    /// A hover that reaches the grid's `Auto` bar while a scroll's fade-in
    /// still runs makes it opaque in the hovering layout, as on a scroll
    /// view: the fade-in already aims at 1.0, so the target alone does not
    /// call for the snap, and left running it would draw the hovered bar
    /// translucent in the frame that hovers it.
    #[test]
    fn hover_completes_a_running_scroll_fade_in_on_the_grid_scrollbar() {
        let (mut element, binding, registry, start) = auto_grid_with_scrollbar_animators();
        element.note_scroll_change();
        // Anchor frame (lazy epoch), then half the fade-in.
        binding.fire_at(start);
        binding.fire_at(start + SCROLLBAR_FADE_IN / 2);
        let fading = element.scrollbar_opacity.value();
        assert!(
            fading > 0.0 && fading < 1.0 && element.scrollbar_opacity.is_animating(),
            "precondition: the scroll's fade-in is under way ({fading})"
        );
        registry.clear();

        element.scrollbar_shared.lock().hover_axis = Some(Axis::Vertical);
        element.tick_scrollbar_fade();

        let opacity = element.scrollbar_opacity.value();
        assert!(
            (opacity - 1.0).abs() < f32::EPSILON,
            "hovered opacity = {opacity}, expected 1.0 at once"
        );
        assert!(
            !element.scrollbar_opacity.is_animating(),
            "the hover stops the fade-in at the hovered value"
        );
        assert_eq!(
            binding.registration_stats().firing(),
            0,
            "nothing animates on after the hover"
        );
        assert!(
            !registry.has_dirty(),
            "the snap marks nothing for a next frame (paint-only: {:?})",
            registry.drain_paint_only()
        );
    }

    /// 2,000 px of rows overflow a 200 px grid.
    const BAR_OVERFLOWS: Size = Size::new(50.0, 200.0);
    /// The same rows fit a 2,000 px grid.
    const BAR_FITS: Size = Size::new(50.0, 2_000.0);

    /// A mounted `Auto` grid of 100 rows of 20 px in `columns` columns of
    /// 50 px, with what a test `LayoutCtx` borrows, so the grid can be laid
    /// out several times under changing sizes. Its scrollbar fields mark
    /// the grid in the harness registry when they move.
    struct ScrollbarReconcileFixture {
        env: crate::environment::Environment,
        owner: crate::layout::LayoutOwner,
        transaction: crate::animation::Transaction,
        harness: crate::test_redraw::TestRedrawHarness,
        _runtime: tokio::runtime::Runtime,
        element: VirtualGridElement,
    }

    impl ScrollbarReconcileFixture {
        fn new(columns: u64) -> Self {
            let env = crate::environment::Environment::new();
            let harness = crate::test_redraw::test_redraw_harness();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime");
            let view = deterministic_grid(
                AxisExtents::uniform(TableIndex::new(100), 20.0).expect("valid uniform test axis"),
                AxisExtents::uniform(TableIndex::new(columns), 50.0)
                    .expect("valid uniform test axis"),
                |_cell| None,
            )
            .scrollbar_visibility(ScrollbarVisibility::Auto);
            let mut element = View::build(&view, &mut harness.build_context(&env));
            let id = element.id;
            for field in [
                &mut element.scrollbar_opacity,
                &mut element.scrollbar_strip_thickness,
                &mut element.scrollbar_track_alpha,
            ] {
                field.attach_explicit(
                    &harness.scheduler,
                    Some((Arc::clone(&harness.registry), id)),
                    Lane::Paint,
                    Activity::Essential,
                );
            }
            let mut mount = MountContext::with_runtime_context(
                RuntimeContext::new(runtime.handle().clone()),
                Arc::clone(&harness.scheduler),
            )
            .with_dirty_registry(Arc::clone(&harness.registry));
            Lifecycle::on_mount(&mut element, &mut mount);
            Self {
                env,
                owner: crate::layout::LayoutOwner::new(),
                transaction: crate::animation::Transaction::default(),
                harness,
                _runtime: runtime,
                element,
            }
        }

        fn lay_out(&mut self, size: Size) {
            let mut ctx = LayoutCtx::for_test(&mut self.owner, &self.env, &self.transaction);
            Element::layout(&mut self.element, BoxConstraints::tight(size), &mut ctx);
        }

        fn push_action(&self, action: ScrollbarPendingAction) {
            self.element.scrollbar_shared.lock().push_action(action);
        }

        /// Run a scroll's fade-in halfway, so the opacity controller has
        /// moved, as it has under a bar the pointer reaches after a scroll.
        /// A rest park that rewound that controller would notify and mark
        /// the grid; on an untouched controller it would not.
        fn run_fade_in_halfway(&mut self) {
            self.element.note_scroll_change();
            let start = Instant::now();
            // Anchor frame (lazy epoch), then half the fade-in.
            self.harness.scheduler.fire_at(start);
            self.harness
                .scheduler
                .fire_at(start + SCROLLBAR_FADE_IN / 2);
            let fading = self.element.scrollbar_opacity.value();
            assert!(
                fading > 0.0 && fading < 1.0,
                "precondition: the fade-in is under way ({fading})"
            );
        }
    }

    /// The grid's scrollbar visuals as a fresh build has them: unlit,
    /// collapsed, no track, nothing animating and no idle fade armed.
    fn assert_grid_scrollbar_at_rest(element: &VirtualGridElement) {
        let thickness = element.scrollbar_style.thickness;
        assert_eq!(element.scrollbar_opacity.value(), 0.0, "opacity");
        assert_eq!(*element.scrollbar_opacity.target(), 0.0, "opacity target");
        assert_eq!(
            element.scrollbar_strip_thickness.value(),
            thickness,
            "strip"
        );
        assert_eq!(
            *element.scrollbar_strip_thickness.target(),
            thickness,
            "strip target"
        );
        assert_eq!(element.scrollbar_track_alpha.value(), 0.0, "track alpha");
        assert_eq!(
            *element.scrollbar_track_alpha.target(),
            0.0,
            "track alpha target"
        );
        assert!(
            !element.scrollbar_opacity.is_animating()
                && !element.scrollbar_strip_thickness.is_animating()
                && !element.scrollbar_track_alpha.is_animating(),
            "no scrollbar animation may run for a bar at rest"
        );
        assert!(
            element.scrollbar_idle_handle.is_none(),
            "no idle fade may be armed for a bar at rest"
        );
        let shared = element.scrollbar_shared.lock();
        assert_eq!(shared.idle_fade_deadline, None);
        assert!(!shared.idle_fade_pending);
    }

    #[test]
    fn removing_a_hovered_grid_scrollbar_clears_its_hover_and_rests_the_next_bar() {
        let mut fixture = ScrollbarReconcileFixture::new(1);
        fixture.lay_out(BAR_OVERFLOWS);
        let expanded = fixture.element.scrollbar_style.thickness_expanded;
        fixture.run_fade_in_halfway();

        // The pointer enters the bar, which holds it lit and expanded.
        fixture.element.scrollbar_shared.lock().hover_axis = Some(Axis::Vertical);
        fixture.lay_out(BAR_OVERFLOWS);
        assert_eq!(fixture.element.scrollbar_opacity.value(), 1.0);
        assert_eq!(fixture.element.scrollbar_strip_thickness.value(), expanded);

        // The rows stop overflowing under the pointer: the bar unmounts and
        // never gets its `MouseLeft`.
        fixture.harness.registry.clear();
        fixture.lay_out(BAR_FITS);
        assert_eq!(fixture.element.v_scrollbar_slot, None);
        assert_eq!(
            fixture.element.scrollbar_shared.lock().hover_axis,
            None,
            "an unmounted bar must not keep the grid hovered"
        );
        assert_grid_scrollbar_at_rest(&fixture.element);
        assert!(
            !fixture.harness.registry.has_dirty(),
            "parking the visuals of a bar that is gone must not ask for another frame"
        );

        // Overflow again: the new bar mounts as a fresh build mounts it.
        fixture.lay_out(BAR_OVERFLOWS);
        assert!(fixture.element.v_scrollbar_slot.is_some());
        assert_eq!(fixture.element.scrollbar_shared.lock().hover_axis, None);
        assert_grid_scrollbar_at_rest(&fixture.element);
        let shared = fixture.element.scrollbar_shared.lock();
        assert_eq!(shared.opacity, 0.0, "the new bar must draw unlit");
        assert_eq!(
            shared.strip_thickness,
            fixture.element.scrollbar_style.thickness
        );
        assert_eq!(shared.track_alpha, 0.0);
    }

    #[test]
    fn removing_a_dragged_grid_scrollbar_clears_its_drag_and_rests_the_next_bar() {
        let mut fixture = ScrollbarReconcileFixture::new(1);
        fixture.lay_out(BAR_OVERFLOWS);
        fixture.run_fade_in_halfway();

        // A thumb press queues `BeginDrag`; the next layout enters the drag,
        // which holds the bar lit and expanded.
        fixture.push_action(ScrollbarPendingAction::BeginDrag {
            axis: Axis::Vertical,
        });
        fixture.lay_out(BAR_OVERFLOWS);
        assert_eq!(
            fixture.element.scrollbar_shared.lock().drag_axis,
            Some(Axis::Vertical)
        );

        fixture.harness.registry.clear();
        fixture.lay_out(BAR_FITS);
        assert_eq!(fixture.element.v_scrollbar_slot, None);
        assert_eq!(
            fixture.element.scrollbar_shared.lock().drag_axis,
            None,
            "an unmounted bar must not keep the grid dragged"
        );
        assert_eq!(
            fixture.element.scrollbar_drag,
            Some(Axis::Vertical),
            "the drag stays live until its session ends"
        );
        assert_grid_scrollbar_at_rest(&fixture.element);
        assert!(
            !fixture.harness.registry.has_dirty(),
            "parking the visuals of a bar that is gone must not ask for another frame"
        );
        // Until that session ends, the drag still owns the grid's input, as a
        // scroll view's drag activity does: a wheel sample is swallowed, not
        // bubbled to an outer scroller.
        let wheel = fixture.element.apply_scroll(
            ScrollInput {
                dx: 0.0,
                dy: -20.0,
                phase: crate::input::TouchPhase::Moved,
                source: crate::input::ScrollSource::Wheel,
                scale: 0.0,
            },
            Instant::now(),
        );
        assert!(
            !wheel.is_ignored(),
            "a live drag whose bar is gone must still swallow the wheel"
        );

        // The host then cancels the session whose holder is gone, and its
        // `EndDrag` ends the drag before the bar comes back.
        fixture.push_action(ScrollbarPendingAction::EndDrag {
            axis: Axis::Vertical,
        });
        fixture.lay_out(BAR_OVERFLOWS);
        let slot = fixture
            .element
            .v_scrollbar_slot
            .expect("overflow mounts a new bar");
        assert_eq!(fixture.element.scrollbar_drag, None);
        assert_eq!(fixture.element.scrollbar_shared.lock().drag_axis, None);
        assert!(!fixture.element.children[slot].retains_pointer_session());
        assert_grid_scrollbar_at_rest(&fixture.element);
    }

    #[test]
    fn a_grid_bar_restored_while_its_drag_is_live_takes_the_drag_back() {
        let mut fixture = ScrollbarReconcileFixture::new(1);
        fixture.lay_out(BAR_OVERFLOWS);
        fixture.push_action(ScrollbarPendingAction::BeginDrag {
            axis: Axis::Vertical,
        });
        fixture.lay_out(BAR_OVERFLOWS);
        let held_id = fixture.element.children[fixture
            .element
            .v_scrollbar_slot
            .expect("the overflowing grid has a bar")]
        .element_id();

        // A sizing pass removes the bar and a later pass of the same layout
        // puts it back, before the host checks the session's holder: the
        // drag is still live, so the restored bar (same id) must keep
        // holding it.
        fixture.lay_out(BAR_FITS);
        assert_eq!(fixture.element.scrollbar_shared.lock().drag_axis, None);
        fixture.lay_out(BAR_OVERFLOWS);
        let slot = fixture
            .element
            .v_scrollbar_slot
            .expect("overflow restores the bar");
        assert_eq!(fixture.element.children[slot].element_id(), held_id);
        assert_eq!(
            fixture.element.scrollbar_shared.lock().drag_axis,
            Some(Axis::Vertical)
        );
        assert!(
            fixture.element.children[slot].retains_pointer_session(),
            "the restored bar must keep the live drag session"
        );
    }

    /// A bar that mounts while the other axis's thumb is dragged must not
    /// take that drag: the dragged bar would stop holding its session, and
    /// the host would cancel it.
    #[test]
    fn a_grid_bar_mounted_during_the_other_axis_drag_leaves_that_drag_alone() {
        // Two 50 px columns overflow the 50 px width, so a horizontal bar
        // stays whatever the height.
        let mut fixture = ScrollbarReconcileFixture::new(2);
        fixture.lay_out(BAR_OVERFLOWS);
        assert!(fixture.element.h_scrollbar_slot.is_some());
        fixture.push_action(ScrollbarPendingAction::BeginDrag {
            axis: Axis::Horizontal,
        });
        fixture.lay_out(BAR_OVERFLOWS);

        // While the horizontal thumb is held, the rows fit and then overflow
        // again: the vertical bar goes and a new one mounts.
        fixture.lay_out(BAR_FITS);
        assert_eq!(fixture.element.v_scrollbar_slot, None);
        fixture.lay_out(BAR_OVERFLOWS);
        let vertical = fixture
            .element
            .v_scrollbar_slot
            .expect("overflow mounts a vertical bar");
        let horizontal = fixture
            .element
            .h_scrollbar_slot
            .expect("the horizontal bar stays");
        assert_eq!(fixture.element.scrollbar_drag, Some(Axis::Horizontal));
        assert_eq!(
            fixture.element.scrollbar_shared.lock().drag_axis,
            Some(Axis::Horizontal),
            "the new vertical bar must not take the horizontal drag"
        );
        assert!(
            fixture.element.children[horizontal].retains_pointer_session(),
            "the dragged horizontal bar keeps its session"
        );
        assert!(!fixture.element.children[vertical].retains_pointer_session());
    }

    /// A suspension drops the queued scrollbar actions, an `EndDrag` among
    /// them, so it ends the drag itself: a bar mounted later must not take
    /// back a drag that no session holds any more.
    #[test]
    fn suspending_realization_ends_the_drag_so_a_later_grid_bar_holds_none() {
        let mut fixture = ScrollbarReconcileFixture::new(1);
        fixture.lay_out(BAR_OVERFLOWS);
        fixture.push_action(ScrollbarPendingAction::BeginDrag {
            axis: Axis::Vertical,
        });
        fixture.lay_out(BAR_OVERFLOWS);
        assert_eq!(fixture.element.scrollbar_drag, Some(Axis::Vertical));

        // The session ends, but a suspension clears its queued `EndDrag`
        // before any layout applies it.
        fixture.push_action(ScrollbarPendingAction::EndDrag {
            axis: Axis::Vertical,
        });
        fixture.element.suspend_realization();
        assert_eq!(
            fixture.element.scrollbar_drag, None,
            "the suspension must end the drag whose `EndDrag` it dropped"
        );

        // The next layout lifts the suspension; the rows fit, then overflow
        // again, so a new bar mounts.
        fixture.lay_out(BAR_FITS);
        assert_eq!(fixture.element.v_scrollbar_slot, None);
        fixture.lay_out(BAR_OVERFLOWS);
        let slot = fixture
            .element
            .v_scrollbar_slot
            .expect("overflow mounts a new bar");
        assert_eq!(fixture.element.scrollbar_shared.lock().drag_axis, None);
        assert!(!fixture.element.children[slot].retains_pointer_session());
    }

    #[test]
    fn removing_a_hovered_grid_bar_lets_the_remaining_bar_fade_as_after_a_leave() {
        // Two 50 px columns overflow the 50 px width, so a horizontal bar
        // stays whatever the height.
        let mut fixture = ScrollbarReconcileFixture::new(2);
        fixture.lay_out(BAR_OVERFLOWS);
        let thickness = fixture.element.scrollbar_style.thickness;
        fixture.element.scrollbar_shared.lock().hover_axis = Some(Axis::Vertical);
        fixture.lay_out(BAR_OVERFLOWS);

        // The rows now fit, the columns still overflow: the hovered vertical
        // bar goes and the horizontal one stays.
        fixture.lay_out(BAR_FITS);
        assert_eq!(fixture.element.v_scrollbar_slot, None);
        assert!(fixture.element.h_scrollbar_slot.is_some());
        assert_eq!(fixture.element.scrollbar_shared.lock().hover_axis, None);
        // The remaining bar collapses and arms its idle fade, as it does when
        // the pointer leaves a bar.
        assert_eq!(
            *fixture.element.scrollbar_strip_thickness.target(),
            thickness
        );
        assert_eq!(*fixture.element.scrollbar_track_alpha.target(), 0.0);
        assert_eq!(*fixture.element.scrollbar_opacity.target(), 1.0);
        assert!(fixture.element.scrollbar_idle_handle.is_some());
        assert!(
            fixture
                .element
                .scrollbar_shared
                .lock()
                .idle_fade_deadline
                .is_some()
        );
    }

    #[test]
    fn hiding_a_hovered_grid_scrollbar_releases_its_hover_and_rests_the_next_bar() {
        let mut fixture = ScrollbarReconcileFixture::new(1);
        fixture.lay_out(BAR_OVERFLOWS);
        fixture.element.scrollbar_shared.lock().hover_axis = Some(Axis::Vertical);
        fixture.lay_out(BAR_OVERFLOWS);

        // A rebuild hides the scrollbars, which removes the hovered bar at
        // once, with no `MouseLeft`.
        let removed = fixture.element.set_scrollbar_visibility(
            ScrollbarVisibility::Hidden,
            &mut fixture.harness.build_context(&fixture.env),
        );
        assert!(removed, "hiding removes the live bar");
        assert_eq!(fixture.element.v_scrollbar_slot, None);
        assert_eq!(fixture.element.scrollbar_shared.lock().hover_axis, None);
        fixture.lay_out(BAR_OVERFLOWS);
        assert_grid_scrollbar_at_rest(&fixture.element);

        // A later rebuild shows them again: the new bar mounts as a fresh
        // build mounts it.
        let removed = fixture.element.set_scrollbar_visibility(
            ScrollbarVisibility::Auto,
            &mut fixture.harness.build_context(&fixture.env),
        );
        assert!(!removed);
        fixture.lay_out(BAR_OVERFLOWS);
        assert!(fixture.element.v_scrollbar_slot.is_some());
        assert_eq!(fixture.element.scrollbar_shared.lock().hover_axis, None);
        assert_grid_scrollbar_at_rest(&fixture.element);
    }

    #[test]
    fn smooth_line_wheel_at_edge_chains_without_rubber_band_or_tween() {
        let physics = ScrollPhysics {
            smooth_wheel: true,
            rubber_band: true,
            ..ScrollPhysics::default()
        };
        let mut element = scroll_test_grid(physics, 5);
        set_test_viewport_pixels(&mut element, ScrollOffset::new(0.0, 40.0));

        let outcome = apply_line_wheel(&mut element, -3.0, Instant::now());

        assert!(outcome.is_ignored());
        assert_eq!(test_viewport_pixels(&element).y, 40.0);
        assert!(!element.momentum.is_active());
    }

    #[test]
    fn trackpad_rubber_band_stretches_and_ended_targets_the_legal_edge() {
        let physics = ScrollPhysics {
            rubber_band: true,
            max_overscroll: 100.0,
            ..ScrollPhysics::default()
        };
        let mut element = scroll_test_grid(physics, 10);
        let now = Instant::now();

        let _ = apply_trackpad(&mut element, 0.0, crate::input::TouchPhase::Started, now);
        let moved = apply_trackpad(
            &mut element,
            30.0,
            crate::input::TouchPhase::Moved,
            now + std::time::Duration::from_millis(16),
        );
        assert!(moved.is_handled());
        assert_eq!(test_viewport_pixels(&element).y, -30.0);

        let ended = apply_trackpad(
            &mut element,
            0.0,
            crate::input::TouchPhase::Ended,
            now + std::time::Duration::from_millis(32),
        );
        assert!(
            ended.is_ignored(),
            "a zero-delta lifecycle marker may bubble"
        );
        assert!(element.momentum.is_tweening());
        assert_eq!(
            element.momentum.tween_target_y(),
            Some(30.0),
            "the local controller supplies the +30 px displacement that returns the signed stretch to zero",
        );
    }

    #[test]
    fn cancelled_trackpad_rubber_band_recovers_synchronously() {
        let physics = ScrollPhysics {
            rubber_band: true,
            max_overscroll: 100.0,
            ..ScrollPhysics::default()
        };
        let mut element = scroll_test_grid(physics, 10);
        let now = Instant::now();

        let _ = apply_trackpad(&mut element, 30.0, crate::input::TouchPhase::Moved, now);
        assert_eq!(
            test_viewport_pixels(&element).y,
            -30.0,
            "precondition: grid is stretched"
        );

        let outcome = apply_trackpad(
            &mut element,
            0.0,
            crate::input::TouchPhase::Cancelled,
            now + std::time::Duration::from_millis(16),
        );

        assert!(outcome.is_handled());
        assert_eq!(test_viewport_pixels(&element).y, 0.0);
        assert!(!element.momentum.is_active());
    }

    #[test]
    fn smooth_wheel_retargets_from_current_offset_over_programmatic_motion() {
        let physics = ScrollPhysics {
            smooth_wheel: true,
            ..ScrollPhysics::default()
        };
        let mut element = scroll_test_grid(physics, 100);
        set_test_viewport_pixels(&mut element, ScrollOffset::new(0.0, 100.0));
        element.momentum.animate_y_to(
            500.0,
            100.0,
            resolved(AnimationSpec::ease_out(std::time::Duration::from_millis(
                200,
            ))),
        );
        assert_eq!(element.momentum.tween_target_y(), Some(500.0));

        let outcome = apply_line_wheel(&mut element, -1.0, Instant::now());

        assert!(outcome.is_handled());
        assert_eq!(test_viewport_pixels(&element).y, 100.0);
        assert_eq!(
            element.momentum.tween_target_y(),
            Some(20.0),
            "anchored wheel controllers target a local displacement rather than a global content offset",
        );
    }

    #[test]
    fn rubber_band_decay_crossing_an_edge_becomes_spring_recovery() {
        let physics = ScrollPhysics {
            rubber_band: true,
            max_overscroll: 100.0,
            ..ScrollPhysics::default()
        };
        let mut element = scroll_test_grid(physics, 5);
        element
            .set_synchronized_viewport_state(GridViewportState {
                position: GridPosition {
                    rows: AxisPosition::new(TableIndex::new(2), 0.0).unwrap(),
                    columns: AxisPosition::START,
                },
                local_displacement: Point::new(0.0, 20.0),
            })
            .unwrap();
        let decay_start = Instant::now();
        element.momentum.note_displacement(
            0.0,
            60.0,
            crate::input::TouchPhase::Moved,
            crate::input::ScrollSource::Wheel,
            decay_start,
        );
        element.momentum.note_displacement(
            0.0,
            0.0,
            crate::input::TouchPhase::Ended,
            crate::input::ScrollSource::Wheel,
            decay_start + std::time::Duration::from_millis(16),
        );
        assert!(element.momentum.is_decaying());

        let env = crate::environment::Environment::new();
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            test_viewport_pixels(&element).y,
            60.0,
            "spring starts from the overshoot"
        );
        assert!(element.momentum.is_tweening());
        assert!(!element.momentum.is_decaying());
        assert_eq!(
            element.momentum.tween_target_y(),
            Some(-20.0),
            "the spring controller emits the local displacement back to the legal edge",
        );
    }

    #[test]
    fn synchronized_rubber_band_offset_preserves_stretch_that_programmatic_set_clamps() {
        let physics = ScrollPhysics {
            rubber_band: true,
            max_overscroll: 100.0,
            ..ScrollPhysics::default()
        };
        let mut element = scroll_test_grid(physics, 5);

        element.set_position(GridPosition::START).unwrap();
        assert_eq!(
            test_viewport_pixels(&element).y,
            0.0,
            "ordinary programmatic offsets remain hard-bounded",
        );

        element
            .set_synchronized_viewport_state(GridViewportState {
                position: GridPosition::START,
                local_displacement: Point::new(0.0, -30.0),
            })
            .unwrap();
        assert_eq!(test_viewport_pixels(&element).y, -30.0);

        let env = crate::environment::Environment::new();
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );
        assert_eq!(test_viewport_pixels(&element).y, -30.0);
    }

    #[test]
    fn negative_synchronized_rubber_band_offset_translates_realized_cells_on_both_axes() {
        let physics = ScrollPhysics {
            rubber_band: true,
            max_overscroll: 100.0,
            ..ScrollPhysics::disabled()
        };
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(3), 20.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(3), 50.0).unwrap(),
            |_cell| Some(Box::new(RectView::new()) as Box<dyn AnyView>),
        )
        .physics(physics);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 20.0)),
            &mut layout_ctx,
        );
        let row_zero_col_zero = element
            .slot_to_cell
            .iter()
            .position(|cell| *cell == CellVicinity::from_u64(0, 0))
            .expect("the leading cell is realized");
        assert_eq!(
            element.child_bounds[row_zero_col_zero].origin,
            Point::ZERO,
            "precondition: the leading cell starts at the viewport origin",
        );

        element
            .set_synchronized_viewport_state(GridViewportState {
                position: GridPosition::START,
                local_displacement: Point::new(-17.0, -23.0),
            })
            .unwrap();

        assert_eq!(
            test_viewport_pixels(&element),
            ScrollOffset::new(-17.0, -23.0)
        );
        assert_eq!(
            element.child_bounds[row_zero_col_zero].origin,
            Point::new(17.0, 23.0),
            "negative synchronized offsets must translate retained geometry into the viewport",
        );
    }

    #[test]
    fn dense_child_bounds_use_each_provider_canonical_anchor_range() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let columns = AxisExtents::provider_backed(Arc::new(CanonicalRangeExtentProvider {
            count: TableIndex::new(8),
        }))
        .unwrap();
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(1), 1.0).unwrap(),
            columns,
            |_cell| Some(Box::new(RectView::new()) as Box<dyn AnyView>),
        )
        .cache_margin(0.0);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let constraints = BoxConstraints::tight(Size::new(8.0, 1.0));
        Element::layout(&mut element, constraints, &mut layout_ctx);

        let anchor = AxisPosition::new(TableIndex::ZERO, 9_999_999_999_999_998.0).unwrap();
        element
            .set_synchronized_viewport_state(GridViewportState {
                position: GridPosition {
                    rows: AxisPosition::START,
                    columns: anchor,
                },
                local_displacement: Point::ZERO,
            })
            .unwrap();
        Element::layout(&mut element, constraints, &mut layout_ctx);

        let column_two = element
            .slot_to_cell
            .iter()
            .position(|cell| *cell == CellVicinity::from_u64(0, 2))
            .expect("the viewport realizes the third dense column");
        let expected = element
            .column_snapshot
            .relative_offset(anchor, TableIndex::new(2))
            .unwrap() as f32;
        assert_eq!(expected, 2.0, "precondition: canonical range rounds once");
        assert_eq!(
            element.child_bounds[column_two],
            Rect::from_xywh(expected, 0.0, 1.0, 1.0),
            "realized child geometry must query the provider's canonical anchor range",
        );
    }

    fn lifecycle_probe_view(
        mounts: &Arc<AtomicUsize>,
        unmounts: &Arc<AtomicUsize>,
    ) -> Box<dyn AnyView> {
        let mount_counter = Arc::clone(mounts);
        let unmount_counter = Arc::clone(unmounts);
        Box::new(
            LifecycleScope::new(RectView::new())
                .on_mount(move |_| {
                    mount_counter.fetch_add(1, Ordering::SeqCst);
                })
                .on_unmount(move |_| {
                    unmount_counter.fetch_add(1, Ordering::SeqCst);
                }),
        )
    }

    #[test]
    fn reconciler_is_sole_recursive_owner_for_virtual_grid_children() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let runtime_ctx = RuntimeContext::new(runtime.handle().clone());
        let mounts = Arc::new(AtomicUsize::new(0));
        let unmounts = Arc::new(AtomicUsize::new(0));
        let mounts_for_builder = Arc::clone(&mounts);
        let unmounts_for_builder = Arc::clone(&unmounts);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(10).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            move |_cell| {
                Some(lifecycle_probe_view(
                    &mounts_for_builder,
                    &unmounts_for_builder,
                ))
            },
        )
        .cache_margin(0.0);
        let mut build_ctx = harness.build_context(&env);
        build_ctx.set_runtime_context(Some(runtime_ctx.clone()));
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            Instant::now(),
            None,
            Some(&runtime_ctx),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
        );
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 40.0)),
            &mut layout_ctx,
        );
        assert!(!element.slot_to_cell.is_empty());

        let mut mount_ctx =
            MountContext::with_runtime_context(runtime_ctx.clone(), Arc::clone(&harness.scheduler))
                .with_dirty_registry(Arc::clone(&harness.registry));
        Lifecycle::on_mount(&mut element, &mut mount_ctx);
        let lifecycle_ctx = LifecycleContext::new(Instant::now(), runtime_ctx)
            .with_state_storage(Some(Arc::clone(&harness.storage)));
        Lifecycle::on_unmount(&mut element, &lifecycle_ctx);

        assert_eq!(mounts.load(Ordering::SeqCst), 0);
        assert_eq!(unmounts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn reconciler_mounts_premount_and_scrolled_in_grid_cells_exactly_once() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let runtime_ctx = RuntimeContext::new(runtime.handle().clone());
        let mounts = Arc::new(AtomicUsize::new(0));
        let unmounts = Arc::new(AtomicUsize::new(0));
        let mounts_for_builder = Arc::clone(&mounts);
        let unmounts_for_builder = Arc::clone(&unmounts);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(20).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            move |_cell| {
                Some(lifecycle_probe_view(
                    &mounts_for_builder,
                    &unmounts_for_builder,
                ))
            },
        )
        .cache_margin(0.0);
        let mut build_ctx = harness.build_context(&env);
        build_ctx.set_runtime_context(Some(runtime_ctx.clone()));
        let mut element = View::build(&view, &mut build_ctx);
        let constraints = BoxConstraints::tight(Size::new(100.0, 40.0));
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            Instant::now(),
            None,
            Some(&runtime_ctx),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
        );
        Element::layout(&mut element, constraints, &mut layout_ctx);
        let initial_cells: HashSet<_> = element.slot_to_cell.iter().copied().collect();
        let initial_count = initial_cells.len();

        let mut mount_ctx =
            MountContext::with_runtime_context(runtime_ctx.clone(), Arc::clone(&harness.scheduler))
                .with_dirty_registry(Arc::clone(&harness.registry));
        Reconciler::mount_tree(&mut element, &mut mount_ctx);
        assert_eq!(mounts.load(Ordering::SeqCst), initial_count);

        set_test_viewport_pixels(&mut element, ScrollOffset::new(0.0, 200.0));
        Element::layout(&mut element, constraints, &mut layout_ctx);
        let current_cells: HashSet<_> = element.slot_to_cell.iter().copied().collect();
        let newly_realized = current_cells.difference(&initial_cells).count();
        let recycled = initial_cells.difference(&current_cells).count();
        assert!(newly_realized > 0 && recycled > 0);
        assert_eq!(
            mounts.load(Ordering::SeqCst),
            initial_count + newly_realized,
        );
        assert_eq!(unmounts.load(Ordering::SeqCst), recycled);

        // Scrollbars materialize from layout after the normal mount walk has
        // passed. They enter through `mount_tree`, and removal leaves no live
        // dynamic child behind.
        element.scrollbar_visibility = ScrollbarVisibility::Always;
        Element::layout(&mut element, constraints, &mut layout_ctx);
        let vertical = element
            .v_scrollbar_slot
            .expect("Always policy creates a vertical scrollbar");
        let horizontal = element
            .h_scrollbar_slot
            .expect("Always policy creates a horizontal scrollbar");
        assert!(element.children[vertical].is_mounted());
        assert!(element.children[horizontal].is_mounted());

        element.scrollbar_visibility = ScrollbarVisibility::Hidden;
        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert!(element.v_scrollbar_slot.is_none());
        assert!(element.h_scrollbar_slot.is_none());

        Reconciler::unmount_tree_with_cleanup(&mut element, Some(&harness.storage), &runtime_ctx);
        assert_eq!(
            unmounts.load(Ordering::SeqCst),
            mounts.load(Ordering::SeqCst),
        );
    }

    /// The colour of the first text primitive in paint order.
    fn first_text_colour(primitives: &[crate::render::Primitive]) -> Option<crate::Color> {
        primitives.iter().find_map(|primitive| match primitive {
            crate::render::Primitive::Text(text) => Some(text.style.color),
            crate::render::Primitive::Group(group) => first_text_colour(&group.primitives),
            _ => None,
        })
    }

    #[test]
    fn an_animated_cell_change_reconciled_at_layout_time_animates() {
        use std::time::Duration;

        use crate::Color;
        use crate::animation::{AnimationClock, FakeAnimationClock};
        use crate::component::AnimationModifiers;
        use crate::component::primitives::TextView;

        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let runtime_ctx = RuntimeContext::new(runtime.handle().clone());
        let t0 = Instant::now();
        let scheduler = crate::scheduler::SchedulerBinding::new(
            Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>,
            crate::app::wake::WakeSlot::new(),
        );
        let recoloured = Arc::new(AtomicBool::new(false));
        let recoloured_for_builder = Arc::clone(&recoloured);
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(1), 20.0).expect("valid uniform test axis"),
            AxisExtents::uniform(TableIndex::new(1), 50.0).expect("valid uniform test axis"),
            move |_cell| {
                let recoloured = recoloured_for_builder.load(Ordering::Relaxed);
                let colour = if recoloured { Color::BLUE } else { Color::RED };
                Some(Box::new(TextView::new("cell").color(colour).animation(
                    AnimationSpec::linear(Duration::from_millis(100)),
                    recoloured,
                )) as Box<dyn AnyView>)
            },
        )
        .cache_margin(0.0);
        let mut build_ctx = harness.build_context(&env);
        build_ctx.set_runtime_context(Some(runtime_ctx.clone()));
        let mut element = View::build(&view, &mut build_ctx);
        let size = Size::new(50.0, 20.0);
        let constraints = BoxConstraints::tight(size);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            t0,
            None,
            Some(&runtime_ctx),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
        );
        Element::layout(&mut element, constraints, &mut layout_ctx);
        let mut mount_ctx =
            MountContext::with_runtime_context(runtime_ctx.clone(), Arc::clone(&scheduler))
                .with_dirty_registry(Arc::clone(&harness.registry));
        Reconciler::mount_tree(&mut element, &mut mount_ctx);
        assert_eq!(scheduler.registration_stats().firing(), 0);

        // The update is reconciled by the next layout, through the context
        // the grid builds for itself there.
        recoloured.store(true, Ordering::Relaxed);
        element
            .apply_content_update(GridContentUpdate::new(1, GridChangeSet::reset()))
            .expect("a newer revision is accepted");
        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert_eq!(
            scheduler.registration_stats().firing(),
            1,
            "the cell's colour change runs on the grid's scheduler"
        );

        let _ = harness.registry.drain_all();
        scheduler.fire_at(t0);
        scheduler.fire_at(t0 + Duration::from_millis(50));
        assert!(
            !harness.registry.drain_paint_only().is_empty(),
            "a tick marks the cell's text for paint"
        );
        let mut render_ctx = RenderContext::new();
        Element::render(&element, &mut render_ctx, size);
        let colour = first_text_colour(render_ctx.primitives()).expect("the cell paints its text");
        assert_ne!(colour, Color::RED);
        assert_ne!(colour, Color::BLUE);

        Reconciler::unmount_tree_with_cleanup(&mut element, Some(&harness.storage), &runtime_ctx);
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[test]
    fn layout_cells_reuses_retained_iteration_storage() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(10).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| {
                Some(Box::new(crate::component::primitives::RectView::new()) as Box<dyn AnyView>)
            },
        );
        let mut element = View::build(&view, &mut build_ctx);
        let constraints = BoxConstraints::tight(Size::new(500.0, 200.0));
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        Element::layout(&mut element, constraints, &mut layout_ctx);
        Element::layout(&mut element, constraints, &mut layout_ctx);

        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        element.layout_cells(&mut layout_ctx);
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

        assert_eq!(
            delta.allocs, 0,
            "VirtualGrid cell layout must iterate retained cells without fresh heap storage; \
             got {} allocations ({} bytes)",
            delta.allocs, delta.alloc_bytes,
        );
    }

    #[test]
    fn cell_layouts_counts_every_realized_cell_on_an_unchanged_frame() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(100), 20.0).expect("valid uniform test axis"),
            AxisExtents::uniform(TableIndex::new(10), 50.0).expect("valid uniform test axis"),
            |_cell| {
                Some(Box::new(crate::component::primitives::RectView::new()) as Box<dyn AnyView>)
            },
        );
        let mut element = View::build(&view, &mut build_ctx);
        let constraints = BoxConstraints::tight(Size::new(500.0, 200.0));
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        Element::layout(&mut element, constraints, &mut layout_ctx);
        let before = element.diagnostics_snapshot();
        Element::layout(&mut element, constraints, &mut layout_ctx);
        let after = element.diagnostics_snapshot();

        assert!(after.realized_cells > 0);
        // An unchanged frame still lays out every realized cell once. This
        // pins that cost, so skipping unchanged frames shows up here as zero.
        assert_eq!(
            after.cell_layouts - before.cell_layouts,
            after.realized_cells
        );
        assert_eq!(after.visible_first_frames, 0);
        assert_eq!(after.overscan_deferred, 0);
        assert_eq!(after.redescribed_cells, 0);
    }

    #[test]
    fn estimated_row_uses_tallest_realized_cell_and_can_exceed_estimate() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::estimated(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                30.0,
            )
            .expect("valid estimated test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |cell| {
                let height = if cell.col == TableIndex::ZERO {
                    20.0
                } else {
                    80.0
                };
                Some(Box::new(RectView::new().frame_height(height)) as Box<dyn AnyView>)
            },
        );
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            element.rows.snapshot().extent_at(TableIndex::ZERO).unwrap(),
            80.0
        );
        for (slot, cell) in element.slot_to_cell.iter().enumerate() {
            assert_eq!(
                element.child_bounds[slot].height(),
                80.0,
                "cell {cell:?} must be restretched to the resolved row height",
            );
        }
    }

    #[test]
    fn newly_realized_column_can_grow_an_already_measured_row() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::estimated(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                30.0,
            )
            .expect("valid estimated test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                100.0,
            )
            .expect("valid uniform test axis"),
            |cell| {
                let height = if cell.col == TableIndex::ZERO {
                    20.0
                } else {
                    80.0
                };
                Some(Box::new(RectView::new().frame_height(height)) as Box<dyn AnyView>)
            },
        )
        .cache_margin(0.0);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let constraints = BoxConstraints::tight(Size::new(99.0, 100.0));

        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert_eq!(
            element.rows.snapshot().extent_at(TableIndex::ZERO).unwrap(),
            20.0
        );

        // The window is half-open: x=1 leaves the trailing edge exactly at
        // column 1's leading edge, so move one pixel farther to expose it.
        set_test_viewport_pixels(&mut element, ScrollOffset::new(2.0, 0.0));
        Element::layout(&mut element, constraints, &mut layout_ctx);

        assert_eq!(
            element.rows.snapshot().extent_at(TableIndex::ZERO).unwrap(),
            80.0
        );
    }

    #[test]
    fn unchanged_blank_window_layout_does_not_allocate_build_context() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let tokio_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let runtime = RuntimeContext::new(tokio_runtime.handle().clone());
        let mut build_ctx = harness.build_context(&env);
        build_ctx.set_runtime_context(Some(runtime.clone()));
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(10).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        );
        let mut element = View::build(&view, &mut build_ctx);
        let constraints = BoxConstraints::tight(Size::new(500.0, 200.0));
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            Instant::now(),
            None,
            Some(&runtime),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
        );

        Element::layout(&mut element, constraints, &mut layout_ctx);
        Element::layout(&mut element, constraints, &mut layout_ctx);
        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        Element::layout(&mut element, constraints, &mut layout_ctx);
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

        assert_eq!(
            delta.allocs, 0,
            "an unchanged blank window needs no cell BuildContext; got {} allocations \
             ({} bytes)",
            delta.allocs, delta.alloc_bytes,
        );
    }

    #[test]
    fn steady_state_recycle_reuses_batch_storage() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let tokio_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let runtime = RuntimeContext::new(tokio_runtime.handle().clone());
        let mut build_ctx = harness.build_context(&env);
        build_ctx.set_runtime_context(Some(runtime.clone()));
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(10).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| {
                Some(Box::new(crate::component::primitives::RectView::new()) as Box<dyn AnyView>)
            },
        )
        .cache_margin(0.0);
        let mut element = View::build(&view, &mut build_ctx);
        let mut mount_ctx =
            MountContext::with_runtime_context(runtime.clone(), Arc::clone(&harness.scheduler))
                .with_dirty_registry(Arc::clone(&harness.registry));
        Lifecycle::on_mount(&mut element, &mut mount_ctx);

        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            Instant::now(),
            None,
            Some(&runtime),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
        );
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 60.0)),
            &mut layout_ctx,
        );

        // Warm a two-cell recycle batch so retained scratch reaches its
        // steady-state capacity, then remove the next row under measurement.
        element.recycle_out_of_range(
            CellRange::new(
                AxisRange::from_u64(1, 4).unwrap(),
                AxisRange::from_u64(0, 2).unwrap(),
            ),
            &mut build_ctx,
        );
        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        element.recycle_out_of_range(
            CellRange::new(
                AxisRange::from_u64(2, 4).unwrap(),
                AxisRange::from_u64(0, 2).unwrap(),
            ),
            &mut build_ctx,
        );
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

        assert!(
            delta.allocs <= 1 && delta.alloc_bytes <= 64,
            "a steady two-cell recycle batch must reuse its slot/node scratch; only the \
             reconciler's batched ElementId set may allocate. Got {} allocations ({} bytes)",
            delta.allocs,
            delta.alloc_bytes,
        );
    }

    #[test]
    fn unchanged_sparse_window_does_not_reprobe_blank_cells() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_for_builder = Arc::clone(&probes);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(10).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            move |_cell| {
                probes_for_builder.fetch_add(1, Ordering::Relaxed);
                None
            },
        );
        let mut element = View::build(&view, &mut build_ctx);
        let constraints = BoxConstraints::tight(Size::new(500.0, 200.0));
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        Element::layout(&mut element, constraints, &mut layout_ctx);
        let first_window_probes = probes.load(Ordering::Relaxed);
        assert!(
            first_window_probes > 0,
            "precondition: the window was probed"
        );

        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert_eq!(
            probes.load(Ordering::Relaxed),
            first_window_probes,
            "an unchanged virtualization window must remember blank cells and avoid \
             calling the builder for the full row-by-column window again",
        );
    }

    #[test]
    fn shifted_sparse_window_probes_only_the_entering_fringe() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_for_builder = Arc::clone(&probes);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(10).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            move |_cell| {
                probes_for_builder.fetch_add(1, Ordering::Relaxed);
                None
            },
        )
        .cache_margin(0.0);
        let mut element = View::build(&view, &mut build_ctx);
        let constraints = BoxConstraints::tight(Size::new(500.0, 200.0));
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        Element::layout(&mut element, constraints, &mut layout_ctx);
        let initial_probes = probes.load(Ordering::Relaxed);
        set_test_viewport_pixels(&mut element, ScrollOffset { x: 0.0, y: 20.0 });
        Element::layout(&mut element, constraints, &mut layout_ctx);

        assert_eq!(
            probes.load(Ordering::Relaxed) - initial_probes,
            10,
            "a one-row scroll across ten columns must probe only ten entering cells",
        );
    }

    #[test]
    fn reset_revision_reprobes_a_previously_blank_window() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let blank = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        );
        let mut element = View::build(&blank, &mut build_ctx);
        let constraints = BoxConstraints::tight(Size::new(100.0, 40.0));
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert_eq!(element.realized_count(), 0, "precondition: cells are blank");

        let populated = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| {
                Some(Box::new(crate::component::primitives::RectView::new()) as Box<dyn AnyView>)
            },
        )
        .content_update(GridContentUpdate::new(1, GridChangeSet::reset()));
        assert_eq!(
            View::rebuild_outcome(&populated, &mut element, &mut build_ctx),
            RebuildOutcome::StructureChanged,
            "building cells for a reset revision mutates grid topology",
        );

        assert_eq!(
            element.realized_count(),
            4,
            "a reset revision must forget cached blank results and probe the window again",
        );
    }

    #[test]
    fn stable_source_revision_keeps_realized_topology_and_reports_content_only() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let grid = || {
            deterministic_grid(
                    AxisExtents::uniform(TableIndex::new(u64::try_from(2).expect("test axis count fits u64")), 20.0).expect("valid uniform test axis"),
                    AxisExtents::uniform(TableIndex::new(u64::try_from(2).expect("test axis count fits u64")), 50.0).expect("valid uniform test axis"),
                    |_cell| {
                        Some(Box::new(crate::component::primitives::RectView::new())
                            as Box<dyn AnyView>)
                    },
                )
                .content_update(GridContentUpdate::new(7, GridChangeSet::reset()))
        };
        let mut element = View::build(&grid(), &mut build_ctx);
        let constraints = BoxConstraints::tight(Size::new(100.0, 40.0));
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(&mut element, constraints, &mut layout_ctx);
        let ids_before: Vec<_> = element.children[..element.realized_count()]
            .iter()
            .map(|node| node.element_id())
            .collect();

        assert_eq!(
            View::rebuild_outcome(&grid(), &mut element, &mut build_ctx),
            RebuildOutcome::ContentChanged,
            "a stable data version may refresh grid configuration but not topology",
        );
        let ids_after: Vec<_> = element.children[..element.realized_count()]
            .iter()
            .map(|node| node.element_id())
            .collect();
        assert_eq!(ids_after, ids_before, "realized cell ids must stay hot");
    }

    #[test]
    fn realized_cells_survive_degenerate_probe_layout() {
        // Regression (client-app symbol-coverage tooltip, "shows one frame
        // then never again" — the live-app half): a flex ancestor's
        // natural-size pass can re-lay a fill-width grid at a BOUNDED width
        // of 0 (remaining == 0 under an unconstrained main proposal, and the
        // grid's natural width is 0 because it is sized by its parent). Such
        // a probe carries no information about visibility — treating its
        // empty visible range as "nothing on screen" tore down every
        // realized cell, and the same frame's real-width pass rebuilt them
        // from scratch: fresh ElementIds every frame, every cell's
        // interaction state (hover, tooltip dwell timers, focus) destroyed,
        // and a self-sustaining rebuild loop from the fresh cells' dirty
        // marks. Realized cells must SURVIVE a degenerate pass.
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);

        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(3).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |cell| {
                Some(
                    Box::new(crate::component::primitives::TextView::new(format!(
                        "cell {} {}",
                        cell.row, cell.col
                    ))) as Box<dyn AnyView>,
                )
            },
        );
        let mut element = View::build(&view, &mut build_ctx);

        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // Real pass: all 6 cells realize.
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 60.0)),
            &mut layout_ctx,
        );
        assert_eq!(element.realized_count(), 6, "precondition: cells realized");
        let ids_before: Vec<_> = element
            .children
            .iter()
            .take(element.slot_to_cell.len())
            .map(|c| c.as_ref().element_id())
            .collect();

        // Degenerate probe: bounded width of ZERO (a flex natural-size pass).
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(0.0, 60.0)),
            &mut layout_ctx,
        );

        // Real pass again: the SAME cell elements must still be realized —
        // not torn down and rebuilt with fresh ids.
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 60.0)),
            &mut layout_ctx,
        );
        let ids_after: Vec<_> = element
            .children
            .iter()
            .take(element.slot_to_cell.len())
            .map(|c| c.as_ref().element_id())
            .collect();
        assert_eq!(
            ids_before, ids_after,
            "a degenerate (zero-extent) probe layout must not tear down \
             realized cells — cell element identity must survive"
        );
    }

    #[test]
    fn degenerate_probe_retains_pending_content_update_for_real_viewport() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(1), 20.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(1), 50.0).unwrap(),
            |_cell| Some(Box::new(RectView::new()) as Box<dyn AnyView>),
        )
        .cache_margin(0.0);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 20.0)),
            &mut layout_ctx,
        );
        let id = element.children[0].element_id();
        element
            .apply_content_update(GridContentUpdate::new(1, GridChangeSet::reset()))
            .unwrap();

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(0.0, 20.0)),
            &mut layout_ctx,
        );

        assert!(element.pending_content_update.is_some());
        assert_eq!(element.children[0].element_id(), id);
    }

    /// Audit C-023: grid cells are ONLY ever realized on the layout path
    /// (`update_visible_range` runs from `Element::layout`), so a styling
    /// scope above the grid must be live during layout — otherwise every
    /// cell bakes in the root env's color/font until a later rebuild.
    #[test]
    fn layout_realized_cells_resolve_scoped_environment() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);

        let view = crate::component::layout::StylingScope::new(
            deterministic_grid(
                AxisExtents::uniform(
                    TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                    20.0,
                )
                .expect("valid uniform test axis"),
                AxisExtents::uniform(
                    TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                    50.0,
                )
                .expect("valid uniform test axis"),
                |_cell| {
                    Some(
                        Box::new(crate::component::primitives::TextView::new("cell"))
                            as Box<dyn AnyView>,
                    )
                },
            ),
            crate::environment::ForegroundColor(crate::style::Color::RED),
        );
        let mut scope = View::build(&view, &mut build_ctx);

        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut scope,
            BoxConstraints::tight(Size::new(100.0, 60.0)),
            &mut layout_ctx,
        );

        let grid = scope.children()[0]
            .as_any()
            .downcast_ref::<VirtualGridElement>()
            .expect("scope wraps the grid");
        assert!(grid.realized_count() > 0, "precondition: cells realized");
        let text = grid.children[0]
            .as_any()
            .downcast_ref::<crate::component::primitives::TextElement>()
            .expect("cell is a text element");
        assert_eq!(
            text.style().color,
            crate::style::Color::RED,
            "layout-realized cells must resolve the scoped foreground color \
             (audit C-023)"
        );
    }

    /// Audit C-023: `.animation_policy(ReducedMotion)` above a VirtualGrid
    /// must reach the grid's layout-time policy cache — the grid refreshes
    /// `current_animation_policy` from the environment every layout pass.
    #[test]
    fn animation_policy_scope_reaches_grid_layout_cache() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);

        let view = crate::component::layout::AnimationPolicyProvider::new(
            deterministic_grid(
                AxisExtents::uniform(
                    TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                    20.0,
                )
                .expect("valid uniform test axis"),
                AxisExtents::uniform(
                    TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                    50.0,
                )
                .expect("valid uniform test axis"),
                |_cell| {
                    Some(
                        Box::new(crate::component::primitives::TextView::new("cell"))
                            as Box<dyn AnyView>,
                    )
                },
            ),
            crate::animation::AnimationPolicy::ReducedMotion,
        );
        let mut provider = View::build(&view, &mut build_ctx);

        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut provider,
            BoxConstraints::tight(Size::new(100.0, 60.0)),
            &mut layout_ctx,
        );

        let grid = provider.children()[0]
            .as_any()
            .downcast_ref::<VirtualGridElement>()
            .expect("provider wraps the grid");
        assert_eq!(
            grid.current_animation_policy,
            crate::animation::AnimationPolicy::ReducedMotion,
            "a reduced-motion scope must reach the grid's layout-time policy \
             cache (audit C-023)"
        );
    }

    #[test]
    fn visible_range_uniform_basic() {
        // 100 rows of 10px each; viewport 50px at offset 0, no cache.
        let axis = AxisExtents::uniform(
            TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
            10.0,
        )
        .expect("valid uniform test axis");
        let r = test_visible_range(&axis, 0.0, 50.0, 0.0);
        assert_eq!(r.start(), TableIndex::ZERO);
        // Exact half-open viewport [0, 50) contains cells 0..5.
        assert_eq!(r.end_exclusive(), TableIndex::new(5));
    }

    #[test]
    fn visible_range_with_offset_and_cache() {
        let axis = AxisExtents::uniform(
            TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
            10.0,
        )
        .expect("valid uniform test axis");
        // offset 200, viewport 50, cache 20 → exact half-open cells [18, 27).
        let r = test_visible_range(&axis, 200.0, 50.0, 20.0);
        assert_eq!(r.start(), TableIndex::new(18));
        assert_eq!(r.end_exclusive(), TableIndex::new(27));
    }

    #[test]
    fn visible_range_clamps_to_axis_ends() {
        let axis = AxisExtents::uniform(
            TableIndex::new(u64::try_from(10).expect("test axis count fits u64")),
            10.0,
        )
        .expect("valid uniform test axis"); // total 100
        // Cache widens below 0 and above total; both ends clamp into range.
        let r = test_visible_range(&axis, 0.0, 100.0, 50.0);
        assert_eq!(r.start(), TableIndex::ZERO);
        assert_eq!(r.end_exclusive(), TableIndex::new(10));
    }

    #[test]
    fn visible_range_empty_axis_is_empty() {
        let axis = AxisExtents::uniform(
            TableIndex::new(u64::try_from(0).expect("test axis count fits u64")),
            10.0,
        )
        .expect("valid uniform test axis");
        assert!(test_visible_range(&axis, 0.0, 100.0, 0.0).is_empty());
    }

    #[test]
    fn visible_range_zero_viewport_is_empty() {
        let axis = AxisExtents::uniform(
            TableIndex::new(u64::try_from(10).expect("test axis count fits u64")),
            10.0,
        )
        .expect("valid uniform test axis");
        assert!(test_visible_range(&axis, 0.0, 0.0, 0.0).is_empty());
    }

    #[test]
    fn visible_range_variable_extents() {
        // Edges at 0,10,30,60,100.
        let axis = AxisExtents::source_backed(
            TableIndex::new(4),
            10.0,
            vec![crate::composites::virtual_grid::AxisExtentBlock {
                start: TableIndex::ZERO,
                extents: vec![10.0, 20.0, 30.0, 40.0].into(),
            }]
            .into(),
        )
        .expect("valid source-backed test axis");
        // offset 25, viewport 40, no cache → lo=25 (cell 1), hi=65 (cell 3).
        let r = test_visible_range(&axis, 25.0, 40.0, 0.0);
        assert_eq!(r.start(), TableIndex::new(1));
        assert_eq!(r.end_exclusive(), TableIndex::new(4));
    }

    #[test]
    fn axis_range_contains_and_empty() {
        let r = AxisRange::from_u64(2, 6).expect("valid test range");
        assert!(r.contains(TableIndex::new(2)));
        assert!(r.contains(TableIndex::new(5)));
        assert!(!r.contains(TableIndex::new(1)));
        assert!(!r.contains(TableIndex::new(6)));
        assert!(!r.is_empty());

        let empty = AxisRange::from_u64(0, 0).expect("valid empty test range");
        assert!(empty.is_empty());
        assert!(!empty.contains(TableIndex::ZERO));
    }

    #[test]
    fn prepared_viewport_rejects_mutually_consistent_position_tamper() {
        let mut element = scroll_test_grid(ScrollPhysics::disabled(), 20);
        let mut prepared = element
            .prepare_viewport(element.viewport, Instant::now())
            .expect("current viewport prepares");
        let tampered_rows = prepared
            .rows
            .advance(prepared.position.rows, 20.0)
            .expect("one-row tamper remains in bounds");
        prepared.position.rows = tampered_rows;
        prepared.row_request.position = tampered_rows;
        prepared.window = calculate_grid_window(
            &prepared.rows,
            &prepared.columns,
            prepared.row_request,
            prepared.column_request,
        )
        .expect("tampered bundle is internally consistent");

        assert_eq!(
            element.set_prepared_viewport(prepared),
            Err(AxisGeometryError::InvalidRange),
            "an internally consistent bundle for a different current position must be rejected",
        );
    }

    #[test]
    fn prepared_viewport_rejects_same_version_sibling_snapshot_tamper() {
        let rows =
            AxisExtents::estimated(TableIndex::new(20), 20.0).expect("valid estimated test rows");
        let base = rows.snapshot();
        let current = base
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::ZERO,
                    extent: 30.0,
                }],
            )
            .expect("current branch is valid");
        let sibling = base
            .applying_measurements(
                AxisPosition::START,
                &[AxisMeasurement {
                    index: TableIndex::ZERO,
                    extent: 40.0,
                }],
            )
            .expect("sibling branch is valid");
        rows.publish(current.extents)
            .expect("current branch publishes");

        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            rows,
            AxisExtents::uniform(TableIndex::new(1), 50.0).expect("valid columns"),
            |_cell| None,
        );
        let mut element = View::build(&view, &mut build_ctx);
        let mut prepared = element
            .prepare_viewport(Size::new(50.0, 60.0), Instant::now())
            .expect("current viewport prepares");
        prepared.rows = sibling.extents;
        prepared.window = calculate_grid_window(
            &prepared.rows,
            &prepared.columns,
            prepared.row_request,
            prepared.column_request,
        )
        .expect("sibling bundle is internally consistent");

        assert_eq!(
            element.set_prepared_viewport(prepared),
            Err(AxisGeometryError::StaleSnapshot),
            "same-lineage, same-version sibling snapshots must not pass the current-state stamp",
        );
    }

    #[test]
    fn prepared_viewport_can_stage_the_next_bounded_viewport_size() {
        let mut element = scroll_test_grid(ScrollPhysics::disabled(), 20);
        let next_viewport = Size::new(element.viewport.width, element.viewport.height + 40.0);
        let prepared = element
            .prepare_viewport(next_viewport, Instant::now())
            .expect("future bounded viewport prepares");
        assert!(
            element.set_prepared_viewport(prepared).is_ok(),
            "a prepared next-size window must be stageable before the matching layout pass",
        );
    }

    #[test]
    fn prepared_viewport_accepts_an_exact_empty_window() {
        let mut element = scroll_test_grid(ScrollPhysics::disabled(), 20);
        let prepared = element
            .prepare_viewport(Size::ZERO, Instant::now())
            .expect("zero viewport prepares an exact empty window");

        assert!(
            element.set_prepared_viewport(prepared).is_ok(),
            "visible, overscan, and predicted empty ranges are valid nested windows",
        );
    }

    #[test]
    fn rebuild_discards_prepared_window_from_version_equal_replacement_axes() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let rows = AxisExtents::uniform(TableIndex::new(20), 20.0).expect("valid initial rows");
        let columns =
            AxisExtents::uniform(TableIndex::new(2), 50.0).expect("valid initial columns");
        let view = deterministic_grid(rows, columns, |_cell| None);
        let mut element = View::build(&view, &mut build_ctx);
        element.viewport = Size::new(50.0, 60.0);
        let prepared = element
            .prepare_viewport(element.viewport, Instant::now())
            .expect("initial viewport prepares");
        element
            .set_prepared_viewport(prepared)
            .expect("initial prepared viewport is current");
        let replacement = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(20), 25.0).expect("valid replacement rows"),
            AxisExtents::uniform(TableIndex::new(2), 60.0).expect("valid replacement columns"),
            |_cell| None,
        );

        replacement.rebuild_outcome(&mut element, &mut build_ctx);

        assert!(
            element.prepared_viewport.is_none(),
            "a prepared bundle must be cleared when equal-version snapshots come from new lineages",
        );
        assert_eq!(
            element
                .realized_window
                .expect("replacement window resolves")
                .row_lineage,
            element.row_snapshot.lineage(),
            "reconciliation must use the replacement row snapshot, not the staged old window",
        );
    }

    #[test]
    fn rebuild_discards_prepared_window_when_cache_policy_changes() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let rows = AxisExtents::uniform(TableIndex::new(20), 20.0).expect("valid rows");
        let columns = AxisExtents::uniform(TableIndex::new(2), 50.0).expect("valid columns");
        let view =
            deterministic_grid(rows.clone(), columns.clone(), |_cell| None).cache_margin(0.0);
        let mut element = View::build(&view, &mut build_ctx);
        element.viewport = Size::new(50.0, 60.0);
        let prepared = element
            .prepare_viewport(element.viewport, Instant::now())
            .expect("zero-cache viewport prepares");
        element
            .set_prepared_viewport(prepared)
            .expect("zero-cache prepared viewport is current");

        deterministic_grid(rows, columns, |_cell| None)
            .cache_margin(80.0)
            .rebuild_outcome(&mut element, &mut build_ctx);

        assert!(
            element.prepared_viewport.is_none(),
            "a declarative cache-policy change must invalidate the staged overscan window",
        );
    }

    #[test]
    fn declarative_updates_coalesce_while_the_viewport_is_degenerate() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let rows = AxisExtents::uniform(TableIndex::new(10), 20.0).expect("valid rows");
        let columns = AxisExtents::uniform(TableIndex::new(2), 50.0).expect("valid columns");
        let base = deterministic_grid(rows.clone(), columns.clone(), |_cell| None);
        let mut element = View::build(&base, &mut build_ctx);
        element.pending_content_update = None;
        let first_cell = CellVicinity::from_u64(1, 0);
        let second_cell = CellVicinity::from_u64(2, 1);
        let first = GridChangeSet::from_range(CellRange::new(
            AxisRange::from_u64(1, 2).unwrap(),
            AxisRange::from_u64(0, 1).unwrap(),
        ));
        let second = GridChangeSet::from_range(CellRange::new(
            AxisRange::from_u64(2, 3).unwrap(),
            AxisRange::from_u64(1, 2).unwrap(),
        ));

        deterministic_grid(rows.clone(), columns.clone(), |_cell| None)
            .content_update(GridContentUpdate::new(1, first))
            .rebuild_outcome(&mut element, &mut build_ctx);
        deterministic_grid(rows, columns, |_cell| None)
            .content_update(GridContentUpdate::new(2, second))
            .rebuild_outcome(&mut element, &mut build_ctx);

        let pending = element
            .pending_content_update
            .as_ref()
            .expect("degenerate viewport retains the accumulated update");
        assert_eq!(pending.revision, 2);
        assert!(pending.changes.intersects(first_cell.row, first_cell.col));
        assert!(pending.changes.intersects(second_cell.row, second_cell.col));
    }

    #[test]
    fn direct_content_update_does_not_inherit_prior_revision_reset() {
        let mut element = scroll_test_grid(ScrollPhysics::disabled(), 20);
        element.pending_content_update = None;
        let changed = CellVicinity::from_u64(2, 0);
        element
            .apply_content_update(GridContentUpdate::new(
                1,
                GridChangeSet::from_range(CellRange::new(
                    AxisRange::from_u64(2, 3).unwrap(),
                    AxisRange::from_u64(0, 1).unwrap(),
                )),
            ))
            .unwrap();
        let pending = element
            .pending_content_update
            .as_ref()
            .expect("direct update remains pending until attributed layout");
        assert!(!pending.changes.is_reset());
        assert!(pending.changes.intersects(changed.row, changed.col));
        assert!(
            !pending
                .changes
                .intersects(TableIndex::new(3), TableIndex::ZERO)
        );
    }

    /// Audit C-076 pin: sub-half-pixel precise deltas must accumulate —
    /// ten -0.2 px trackpad ticks are ~2 px of real motion, not zero.
    #[test]
    fn sub_half_pixel_deltas_accumulate_into_scroll() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);

        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(10).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(2).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        );
        let mut element = View::build(&view, &mut build_ctx);

        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 60.0)),
            &mut layout_ctx,
        );

        let before = test_viewport_pixels(&element).y;
        let now = Instant::now();
        for _ in 0..10 {
            element.apply_scroll(
                ScrollInput {
                    dx: 0.0,
                    dy: -0.2,
                    phase: crate::input::TouchPhase::Moved,
                    source: crate::input::ScrollSource::Trackpad,
                    scale: 0.0,
                },
                now,
            );
        }
        assert!(
            test_viewport_pixels(&element).y - before >= 1.5,
            "ten -0.2 px precise deltas must accumulate into ~2 px of scroll, got {}",
            test_viewport_pixels(&element).y - before
        );
    }

    #[test]
    fn layout_clamps_each_bounded_axis_independently() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(5).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(5).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        );

        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut width_unbounded = View::build(&view, &mut build_ctx);
        set_test_viewport_pixels(&mut width_unbounded, ScrollOffset::new(25.0, 500.0));
        Element::layout(
            &mut width_unbounded,
            BoxConstraints::new(Size::ZERO, Size::new(f32::INFINITY, 60.0)),
            &mut layout_ctx,
        );
        assert_eq!(
            test_viewport_pixels(&width_unbounded),
            ScrollOffset::new(25.0, 40.0),
            "bounded height must clamp even when width is an unbounded probe; \
             the unbounded x offset must survive for a later restretch",
        );

        let mut height_unbounded = View::build(&view, &mut build_ctx);
        set_test_viewport_pixels(&mut height_unbounded, ScrollOffset::new(500.0, 25.0));
        Element::layout(
            &mut height_unbounded,
            BoxConstraints::new(Size::ZERO, Size::new(60.0, f32::INFINITY)),
            &mut layout_ctx,
        );
        assert_eq!(
            test_viewport_pixels(&height_unbounded),
            ScrollOffset::new(40.0, 25.0),
            "bounded width must clamp even when height is an unbounded probe; \
             the unbounded y offset must survive for a later restretch",
        );
    }

    #[test]
    fn pre_layout_offset_is_latent_until_first_bounded_virtual_grid_layout() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(50).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(20).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        );
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        set_test_viewport_pixels(&mut element, ScrollOffset::new(950.0, 1_200.0));

        assert_eq!(
            test_viewport_pixels(&element),
            ScrollOffset::new(950.0, 1_000.0),
            "an anchored position can name the logical end but cannot encode pixels beyond it",
        );
        assert_eq!(test_effective_viewport_pixels(&element), ScrollOffset::ZERO);

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 60.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            test_viewport_pixels(&element),
            ScrollOffset::new(900.0, 940.0)
        );
        assert_eq!(
            test_effective_viewport_pixels(&element),
            ScrollOffset::new(900.0, 940.0)
        );
    }

    #[test]
    fn rebuild_clamps_shrunk_data_before_rewindowing_bounded_axis() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let tokio_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let runtime = RuntimeContext::new(tokio_runtime.handle().clone());
        let mut build_ctx = harness.build_context(&env);
        build_ctx.set_runtime_context(Some(runtime.clone()));
        let grid = |rows: usize, version: u64| {
            deterministic_grid(
                AxisExtents::uniform(
                    TableIndex::new(u64::try_from(rows).expect("test axis count fits u64")),
                    20.0,
                )
                .expect("valid uniform test axis"),
                AxisExtents::uniform(
                    TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                    50.0,
                )
                .expect("valid uniform test axis"),
                |cell| {
                    Some(
                        Box::new(crate::component::primitives::TextView::new(format!(
                            "row {}",
                            cell.row
                        ))) as Box<dyn AnyView>,
                    )
                },
            )
            .cache_margin(0.0)
            .content_update(GridContentUpdate::new(version, GridChangeSet::reset()))
        };

        let mut element = View::build(&grid(100, 0), &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            Instant::now(),
            None,
            Some(&runtime),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
        );
        Element::layout(
            &mut element,
            BoxConstraints::new(Size::ZERO, Size::new(f32::INFINITY, 60.0)),
            &mut layout_ctx,
        );
        set_test_viewport_pixels(&mut element, ScrollOffset::new(0.0, 1_900.0));

        assert!(View::rebuild(&grid(5, 1), &mut element, &mut build_ctx));
        assert_eq!(
            test_viewport_pixels(&element).y,
            40.0,
            "row shrink must clamp against the last bounded-height viewport \
             before rebuilding the visible window",
        );
        assert!(
            element.realized_count() > 0,
            "shrunk data must still realize cells"
        );
        assert!(
            element.child_bounds[..element.realized_count()]
                .iter()
                .any(|bounds| bounds.origin.y >= 0.0 && bounds.origin.y < 60.0),
            "at least one refreshed cell must land inside the viewport instead \
             of remaining above it at the stale pre-filter offset",
        );
    }

    #[test]
    fn bounded_edge_clamp_cancels_active_momentum() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(5).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        )
        .physics(ScrollPhysics::default());
        let mut element = View::build(&view, &mut build_ctx);

        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );

        let t0 = Instant::now();
        element.momentum.note_scroll(
            0.0,
            20.0,
            crate::input::TouchPhase::Started,
            crate::input::ScrollSource::Wheel,
            ScrollOffset::new(0.0, 20.0),
            t0,
        );
        for i in 1..=4_u16 {
            element.momentum.note_scroll(
                0.0,
                20.0,
                crate::input::TouchPhase::Moved,
                crate::input::ScrollSource::Wheel,
                ScrollOffset::new(0.0, 20.0 + 20.0 * f32::from(i)),
                t0 + std::time::Duration::from_millis(u64::from(i) * 16),
            );
        }
        element.momentum.note_scroll(
            0.0,
            0.0,
            crate::input::TouchPhase::Ended,
            crate::input::ScrollSource::Wheel,
            ScrollOffset::new(0.0, 100.0),
            t0 + std::time::Duration::from_millis(80),
        );
        assert!(
            element.momentum.is_active(),
            "precondition: fling is active"
        );

        set_test_viewport_pixels(&mut element, ScrollOffset::new(0.0, 100.0));
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );
        assert_eq!(
            test_viewport_pixels(&element).y,
            40.0,
            "offset must clamp to the content edge"
        );
        assert!(
            !element.momentum.is_active(),
            "a fling that crossed a bounded edge must stop immediately",
        );
    }

    #[test]
    fn direct_user_scroll_interrupts_active_grid_momentum() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        )
        .physics(ScrollPhysics::default());
        let mut element = View::build(&view, &mut build_ctx);

        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );

        let t0 = Instant::now();
        element.momentum.note_scroll(
            0.0,
            20.0,
            crate::input::TouchPhase::Started,
            crate::input::ScrollSource::Wheel,
            ScrollOffset::new(0.0, 20.0),
            t0,
        );
        for i in 1..=4_u16 {
            element.momentum.note_scroll(
                0.0,
                20.0,
                crate::input::TouchPhase::Moved,
                crate::input::ScrollSource::Wheel,
                ScrollOffset::new(0.0, 20.0 + 20.0 * f32::from(i)),
                t0 + std::time::Duration::from_millis(u64::from(i) * 16),
            );
        }
        element.momentum.note_scroll(
            0.0,
            0.0,
            crate::input::TouchPhase::Ended,
            crate::input::ScrollSource::Wheel,
            ScrollOffset::new(0.0, 100.0),
            t0 + std::time::Duration::from_millis(80),
        );
        assert!(
            element.momentum.is_active(),
            "precondition: fling is active"
        );
        set_test_viewport_pixels(&mut element, ScrollOffset::new(0.0, 100.0));

        let outcome = element.apply_scroll(
            ScrollInput {
                dx: 0.0,
                dy: -10.0,
                phase: crate::input::TouchPhase::Moved,
                source: crate::input::ScrollSource::Trackpad,
                scale: 0.0,
            },
            t0 + std::time::Duration::from_millis(96),
        );

        assert!(outcome.is_handled());
        assert_eq!(test_viewport_pixels(&element).y, 110.0);
        assert!(
            !element.momentum.is_active(),
            "direct user input must own the grid instead of being overwritten by the previous controller",
        );
    }

    #[test]
    fn cancelled_pan_cleans_momentum_while_scrollbar_drag_owns_grid() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        )
        .physics(ScrollPhysics::default());
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );

        let now = Instant::now();
        element.momentum.animate_y_to(
            200.0,
            100.0,
            resolved(crate::animation::AnimationSpec::linear(
                std::time::Duration::from_secs(1),
            )),
        );
        assert!(element.momentum.is_active());
        set_test_viewport_pixels(&mut element, ScrollOffset::new(0.0, 100.0));
        element.scrollbar_drag = Some(Axis::Vertical);
        element.scrollbar_shared.lock().drag_axis = Some(Axis::Vertical);

        let outcome = element.apply_scroll(
            ScrollInput {
                dx: 0.0,
                dy: 0.0,
                phase: crate::input::TouchPhase::Cancelled,
                source: crate::input::ScrollSource::Trackpad,
                scale: 0.0,
            },
            now,
        );

        assert!(
            outcome.is_ignored(),
            "cleanup-only Cancel must still bubble"
        );
        assert_eq!(test_viewport_pixels(&element).y, 100.0);
        assert!(!element.momentum.is_active());
        assert_eq!(element.scrollbar_drag, Some(Axis::Vertical));
        assert_eq!(
            element.scrollbar_shared.lock().drag_axis,
            Some(Axis::Vertical)
        );
    }

    #[test]
    fn scrollbar_page_step_interrupts_active_grid_momentum() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let tokio_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let runtime = RuntimeContext::new(tokio_runtime.handle().clone());
        let mut build_ctx = harness.build_context(&env);
        build_ctx.set_runtime_context(Some(runtime.clone()));
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        )
        .physics(ScrollPhysics::default());
        let mut element = View::build(&view, &mut build_ctx);
        let mut mount_ctx =
            MountContext::with_runtime_context(runtime.clone(), Arc::clone(&harness.scheduler))
                .with_dirty_registry(Arc::clone(&harness.registry));
        Lifecycle::on_mount(&mut element, &mut mount_ctx);

        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            Instant::now(),
            None,
            Some(&runtime),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
        );
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );
        set_test_viewport_pixels(&mut element, ScrollOffset::new(0.0, 100.0));
        element.momentum.animate_y_to(
            400.0,
            test_viewport_pixels(&element).y,
            resolved(AnimationSpec::ease_out(std::time::Duration::from_millis(
                200,
            ))),
        );
        assert!(
            element.momentum.is_active(),
            "precondition: tween is active"
        );
        element
            .scrollbar_shared
            .lock()
            .push_action(ScrollbarPendingAction::PageStep {
                axis: Axis::Vertical,
                direction: 1,
            });

        element.apply_pending_scrollbar_action();

        assert_eq!(test_viewport_pixels(&element).y, 160.0);
        assert!(
            !element.momentum.is_active(),
            "a user page step must not be overwritten by the previous controller",
        );
    }

    #[test]
    fn auto_scrollbar_keeps_identity_through_unbounded_measure_probe() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        )
        .scrollbar_visibility(ScrollbarVisibility::Auto);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );
        let first_slot = element
            .v_scrollbar_slot
            .expect("bounded overflow must create an Auto scrollbar");
        let first_id = element.children[first_slot].element_id();

        Element::layout(
            &mut element,
            BoxConstraints::new(Size::new(50.0, 0.0), Size::new(50.0, f32::INFINITY)),
            &mut layout_ctx,
        );
        let probe_slot = element
            .v_scrollbar_slot
            .expect("a non-authoritative unbounded probe must retain the inert node");
        assert_eq!(element.children[probe_slot].element_id(), first_id);

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );
        let restretched_slot = element.v_scrollbar_slot.unwrap();
        assert_eq!(element.children[restretched_slot].element_id(), first_id);
    }

    #[test]
    fn pre_layout_offset_survives_unbounded_grid_layout_for_bounded_restretch() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let tokio_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let runtime = RuntimeContext::new(tokio_runtime.handle().clone());
        let mut build_ctx = harness.build_context(&env);
        build_ctx.set_runtime_context(Some(runtime.clone()));
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(20).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| {
                Some(Box::new(crate::component::primitives::RectView::new()) as Box<dyn AnyView>)
            },
        )
        .cache_margin(0.0);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::new(
            &mut owner,
            &env,
            &transaction,
            Instant::now(),
            None,
            Some(&runtime),
            Some(&harness.storage),
            crate::layout::EdgeInsets::ZERO,
        );
        let bounded = BoxConstraints::tight(Size::new(50.0, 60.0));
        set_test_viewport_pixels(&mut element, ScrollOffset::new(0.0, 500.0));

        Element::layout(
            &mut element,
            BoxConstraints::new(Size::new(50.0, 0.0), Size::new(50.0, f32::INFINITY)),
            &mut layout_ctx,
        );
        assert_eq!(
            test_viewport_pixels(&element).y,
            400.0,
            "the pre-layout anchor stops at the logical end of the row axis",
        );
        let row_zero = element.cell_to_slot[&CellVicinity::from_u64(0, 0)];
        assert_eq!(element.child_bounds[row_zero].origin.y, 0.0);

        Element::layout(&mut element, bounded, &mut layout_ctx);
        assert_eq!(test_viewport_pixels(&element).y, 340.0);
        let row_seventeen = element.cell_to_slot[&CellVicinity::from_u64(17, 0)];
        assert_eq!(element.child_bounds[row_seventeen].origin.y, 0.0);
    }

    #[test]
    fn mixed_bounded_grid_mutation_preserves_the_unbounded_peer_axis() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(20).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(20).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        );
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 60.0)),
            &mut layout_ctx,
        );
        set_test_viewport_pixels(&mut element, ScrollOffset::new(100.0, 100.0));
        Element::layout(
            &mut element,
            BoxConstraints::new(Size::new(100.0, 0.0), Size::new(100.0, f32::INFINITY)),
            &mut layout_ctx,
        );

        set_test_viewport_pixels(&mut element, ScrollOffset::new(120.0, 140.0));
        assert_eq!(
            test_viewport_pixels(&element),
            ScrollOffset::new(120.0, 140.0),
            "setting bounded x must not clamp latent unbounded y state to zero",
        );
        assert_eq!(
            test_effective_viewport_pixels(&element),
            ScrollOffset::new(120.0, 0.0)
        );

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 60.0)),
            &mut layout_ctx,
        );
        assert_eq!(
            test_effective_viewport_pixels(&element),
            ScrollOffset::new(120.0, 140.0)
        );
    }

    #[test]
    fn focus_reveal_uses_minimum_scroll_for_fitting_offscreen_cell() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        );
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 100.0)),
            &mut layout_ctx,
        );
        let viewport = Rect::from_xywh(0.0, 0.0, 50.0, 100.0);
        let cell = Rect::from_xywh(0.0, 110.0, 50.0, 10.0);

        let reveal =
            EventHandler::scroll_rect_into_view(&mut element, cell, viewport, Instant::now())
                .expect("offscreen cell must be revealed");

        assert_eq!(test_viewport_pixels(&element).y, 20.0);
        assert_eq!(reveal.content_translation.y, -20.0);
    }

    #[test]
    fn focus_reveal_reports_translation_when_clearing_rubber_band_stretch() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(2), 20.0).expect("valid rows"),
            AxisExtents::uniform(TableIndex::new(1), 50.0).expect("valid columns"),
            |_cell| Some(Box::new(RectView::new()) as Box<dyn AnyView>),
        )
        .physics(ScrollPhysics {
            rubber_band: true,
            ..ScrollPhysics::default()
        });
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );
        element
            .set_synchronized_viewport_state(GridViewportState {
                position: GridPosition::START,
                local_displacement: Point::new(0.0, -20.0),
            })
            .expect("leading rubber-band stretch is viewport-local");
        let slot = element.cell_to_slot[&CellVicinity::from_u64(0, 0)];
        let before = element.child_bounds[slot];
        let viewport = Rect::from_xywh(0.0, 0.0, 50.0, 60.0);

        let reveal =
            EventHandler::scroll_rect_into_view(&mut element, before, viewport, Instant::now())
                .expect("clearing stretch changes the descendant's rendered position");
        let after = element.child_bounds[slot];
        let translated_origin = before.origin + reveal.content_translation;

        assert_eq!(reveal.content_translation, Point::new(0.0, -20.0));
        assert_eq!(
            translated_origin, after.origin,
            "an outer focus router applying the reported translation must reach current bounds",
        );
    }

    #[test]
    fn auto_scrollbar_scroll_activity_arms_idle_deadline_directly() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(100).expect("test axis count fits u64")),
                20.0,
            )
            .expect("valid uniform test axis"),
            AxisExtents::uniform(
                TableIndex::new(u64::try_from(1).expect("test axis count fits u64")),
                50.0,
            )
            .expect("valid uniform test axis"),
            |_cell| None,
        )
        .scrollbar_visibility(ScrollbarVisibility::Auto);
        let mut element = View::build(&view, &mut build_ctx);

        element.note_scroll_change();

        assert!(
            element.scrollbar_shared.lock().idle_fade_deadline.is_some(),
            "scroll activity must establish the fade deadline immediately; a paint-only scroll cannot rely on a later layout to arm it",
        );
    }

    /// F-1: the grid's idle fade starts in the frame that starts at its
    /// deadline, also when that frame's slot began before it. Compared
    /// against V(k), the deadline would read as ahead, and the registration
    /// would park on it and fire again in the next slot.
    #[test]
    fn the_idle_fade_starts_in_a_frame_that_starts_at_its_deadline_mid_slot() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(100), 20.0).expect("valid uniform test axis"),
            AxisExtents::uniform(TableIndex::new(1), 50.0).expect("valid uniform test axis"),
            |_cell| None,
        )
        .scrollbar_visibility(ScrollbarVisibility::Auto);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(50.0, 60.0)),
            &mut layout_ctx,
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let mut mount = MountContext::with_runtime_context(
            RuntimeContext::new(runtime.handle().clone()),
            Arc::clone(&harness.scheduler),
        )
        .with_dirty_registry(Arc::clone(&harness.registry));
        Lifecycle::on_mount(&mut element, &mut mount);
        let start = harness.scheduler.current_frame_time();
        element.last_frame_time = start;
        element.note_scroll_change();
        let deadline = start + SCROLLBAR_IDLE_DELAY;
        assert_eq!(
            element.scrollbar_shared.lock().idle_fade_deadline,
            Some(deadline)
        );

        let fired = harness
            .scheduler
            .fire_mid_slot(deadline - std::time::Duration::from_millis(3), deadline);

        assert!(fired.layout_targets.contains(&element.id), "{fired:?}");
        assert!(
            element.scrollbar_shared.lock().idle_fade_pending,
            "the deadline passed at the frame's start"
        );
        assert!(
            !element
                .scrollbar_idle_handle
                .as_ref()
                .expect("the fired registration is kept")
                .is_active(),
            "the fade's registration stops once it fired"
        );
    }

    #[test]
    fn realization_budget_fails_closed_before_builder_and_recovers() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let builds = Arc::new(AtomicUsize::new(0));
        let build_count = Arc::clone(&builds);
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(3), 10.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(3), 10.0).unwrap(),
            move |_cell| {
                build_count.fetch_add(1, Ordering::Relaxed);
                Some(Box::new(RectView::new()) as Box<dyn AnyView>)
            },
        )
        .cache_margin(0.0)
        .realization_budget(crate::composites::RealizationBudget::try_new(4).unwrap());
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let constraints = BoxConstraints::tight(Size::new(20.0, 20.0));

        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert_eq!(builds.load(Ordering::Relaxed), 4);
        assert_eq!(element.realization_error(), None);
        assert_eq!(element.realized_count(), 4);

        element.pending_row_measurements.push(AxisMeasurement {
            index: TableIndex::ZERO,
            extent: 10.0,
        });
        element
            .pending_column_intrinsic_measurements
            .push(AxisMeasurement {
                index: TableIndex::ZERO,
                extent: 10.0,
            });
        element.set_realization_budget(crate::composites::RealizationBudget::try_new(3).unwrap());
        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert_eq!(
            element.realization_error(),
            Some(AxisGeometryError::RealizationBudgetExceeded {
                required: 4,
                limit: 3,
            }),
        );
        assert_eq!(builds.load(Ordering::Relaxed), 4);
        assert_eq!(
            element.realized_count(),
            4,
            "retained topology is recoverable"
        );
        assert!(Element::hit_test_transparent(&element));
        assert!(!Element::retains_pointer_session(&element));
        assert!(Accessible::is_semantic_boundary(&element));
        assert!(Accessible::accessibility_child_hidden(&element, 0));
        assert!(element.take_row_measurements().is_empty());
        assert!(element.take_column_intrinsic_measurements().is_empty());
        assert!(
            element
                .child_bounds
                .iter()
                .all(|bounds| *bounds == Rect::ZERO)
        );

        element.set_realization_budget(crate::composites::RealizationBudget::try_new(4).unwrap());
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::ZERO),
            &mut layout_ctx,
        );
        assert_eq!(
            element.realization_error(),
            Some(AxisGeometryError::RealizationBudgetExceeded {
                required: 4,
                limit: 3,
            }),
            "a degenerate probe adopted no authorized window and may not clear the fail-closed boundary",
        );
        assert!(Element::hit_test_transparent(&element));
        assert!(Accessible::is_semantic_boundary(&element));
        assert!(Accessible::accessibility_child_hidden(&element, 0));

        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert_eq!(element.realization_error(), None);
        assert_eq!(builds.load(Ordering::Relaxed), 4);
        assert!(!Element::hit_test_transparent(&element));
        assert!(!Accessible::is_semantic_boundary(&element));
        assert!(
            element
                .child_bounds
                .iter()
                .any(|bounds| *bounds != Rect::ZERO)
        );
    }

    #[test]
    fn budget_failure_recovers_to_a_structural_empty_axis_and_recycles_stale_cells() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let builds = Arc::new(AtomicUsize::new(0));
        let build_count = Arc::clone(&builds);
        let view = deterministic_grid(
            AxisExtents::uniform(TableIndex::new(2), 10.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(2), 10.0).unwrap(),
            move |_cell| {
                build_count.fetch_add(1, Ordering::Relaxed);
                Some(Box::new(RectView::new()) as Box<dyn AnyView>)
            },
        )
        .cache_margin(0.0)
        .realization_budget(crate::composites::RealizationBudget::try_new(4).unwrap());
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let constraints = BoxConstraints::tight(Size::new(20.0, 20.0));

        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert_eq!(element.realized_count(), 4);
        element.set_realization_budget(crate::composites::RealizationBudget::try_new(3).unwrap());
        Element::layout(&mut element, constraints, &mut layout_ctx);
        assert!(element.realization_error().is_some());
        assert_eq!(element.realized_count(), 4);

        let adoption = element
            .prepare_axis_adoption_at(
                AxisExtents::uniform(TableIndex::ZERO, 10.0).unwrap(),
                element.cols.clone(),
                GridPosition::START,
                constraints.max,
                Instant::now(),
            )
            .unwrap();
        element.adopt_prepared_axis_pair(adoption, None).unwrap();
        Element::layout(&mut element, constraints, &mut layout_ctx);

        assert_eq!(element.realization_error(), None);
        assert_eq!(element.realized_count(), 0);
        assert_eq!(builds.load(Ordering::Relaxed), 4);
        assert!(!Element::hit_test_transparent(&element));
        assert!(!Accessible::is_semantic_boundary(&element));
    }

    #[test]
    fn u64_max_tiny_provider_window_is_rejected_without_logical_iteration() {
        let env = crate::environment::Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let builds = Arc::new(AtomicUsize::new(0));
        let build_count = Arc::clone(&builds);
        let axis = || {
            AxisExtents::provider_backed(Arc::new(TinyExtentProvider {
                count: TableIndex::new(u64::MAX),
            }))
            .unwrap()
        };
        let view = deterministic_grid(axis(), axis(), move |_cell| {
            build_count.fetch_add(1, Ordering::Relaxed);
            Some(Box::new(RectView::new()) as Box<dyn AnyView>)
        })
        .cache_margin(0.0);
        let mut element = View::build(&view, &mut build_ctx);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(1.0, 1.0)),
            &mut layout_ctx,
        );
        assert_eq!(builds.load(Ordering::Relaxed), 0);
        assert_eq!(
            element.realization_error(),
            Some(AxisGeometryError::RealizationBudgetExceeded {
                required: u128::from(u64::MAX) * u128::from(u64::MAX),
                limit: crate::composites::RealizationBudget::default().max_frame_items(),
            }),
        );
    }
}
